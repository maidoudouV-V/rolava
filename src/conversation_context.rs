use std::collections::HashSet;

use anyhow::Result;

use crate::ai_provider::{ReasoningPayload, ToolChatMessage};

fn has_replayable_response(message: &ToolChatMessage) -> bool {
    matches!(
        message,
        ToolChatMessage::Assistant {
            reasoning: Some(ReasoningPayload::Structured(payload)),
            ..
        } if matches!(payload.get("provider").and_then(|value| value.as_str()),
            Some("gemini" | "openai_responses"))
    )
}

/// 一个只在当前进程内保留的完整工具调用轮次。
#[derive(Debug, Clone)]
pub struct ToolRoundHistory {
    assistant: ToolChatMessage,
    tool_results: Vec<ToolChatMessage>,
}

impl ToolRoundHistory {
    /// Gemini 和 Responses 原始响应随工具协议保留，签名、推理和内容块原样回传。
    pub fn new(assistant: ToolChatMessage, tool_results: Vec<ToolChatMessage>) -> Result<Self> {
        let preserve_response = has_replayable_response(&assistant);
        let assistant = match assistant {
            ToolChatMessage::Assistant {
                content,
                reasoning,
                tool_calls,
            } if !tool_calls.is_empty() => ToolChatMessage::Assistant {
                content,
                reasoning: if preserve_response { reasoning } else { None },
                tool_calls,
            },
            _ => anyhow::bail!("内存工具轮次缺少 assistant tool_calls"),
        };
        let history = Self {
            assistant,
            tool_results,
        };
        history.validate()?;
        Ok(history)
    }

    fn extend_messages(&self, messages: &mut Vec<ToolChatMessage>) {
        messages.push(self.assistant.clone());
        messages.extend(self.tool_results.iter().cloned());
    }

    pub fn has_replayable_response(&self) -> bool {
        has_replayable_response(&self.assistant)
    }

    fn validate(&self) -> Result<()> {
        let ToolChatMessage::Assistant { tool_calls, .. } = &self.assistant else {
            anyhow::bail!("内存工具轮次的首条消息不是 assistant");
        };
        let expected_ids = tool_calls
            .iter()
            .map(|call| call.id.as_str())
            .collect::<HashSet<_>>();
        if expected_ids.len() != tool_calls.len() {
            anyhow::bail!("内存工具轮次包含重复的 tool_call ID");
        }

        let mut actual_ids = HashSet::new();
        for result in &self.tool_results {
            let ToolChatMessage::Tool { tool_call_id, .. } = result else {
                anyhow::bail!("内存工具轮次包含非 tool 结果");
            };
            if !actual_ids.insert(tool_call_id.as_str()) {
                anyhow::bail!("内存工具轮次包含重复的 tool 结果");
            }
        }
        if expected_ids != actual_ids {
            anyhow::bail!("内存工具轮次的调用和结果无法一一对应");
        }
        Ok(())
    }
}

/// 一次主处理产生的全部工具轮次及其在可见聊天记录中的位置。
#[derive(Debug, Clone)]
pub struct ActiveToolHistory {
    pub after_message_id: Option<i64>,
    rounds: Vec<ToolRoundHistory>,
    suppressed_message_ids: HashSet<i64>,
}

impl ActiveToolHistory {
    pub fn new(
        after_message_id: Option<i64>,
        rounds: Vec<ToolRoundHistory>,
        suppressed_message_ids: impl IntoIterator<Item = i64>,
    ) -> Result<Self> {
        if rounds.is_empty() {
            anyhow::bail!("不能保存空的工具历史");
        }
        let history = Self {
            after_message_id,
            rounds,
            suppressed_message_ids: suppressed_message_ids.into_iter().collect(),
        };
        history.validate()?;
        Ok(history)
    }

    pub fn suppresses_message(&self, message_id: i64) -> bool {
        self.suppressed_message_ids.contains(&message_id)
    }

    pub fn extend_messages(&self, messages: &mut Vec<ToolChatMessage>) {
        for round in &self.rounds {
            round.extend_messages(messages);
        }
    }

    fn retain_visible_messages(&mut self, visible_ids: &HashSet<i64>) {
        self.suppressed_message_ids
            .retain(|message_id| visible_ids.contains(message_id));
    }

    fn validate(&self) -> Result<()> {
        for round in &self.rounds {
            round.validate()?;
        }
        Ok(())
    }
}

/// 原始模型回复与实际发送的 QQ 气泡对应，回传时保留完整协议载荷。
#[derive(Debug)]
struct AssistantResponseHistory {
    assistant: ToolChatMessage,
    message_ids: Vec<i64>,
}

/// 单个 ConversationActor 在本次进程生命周期内维护的上下文布局。
#[derive(Debug, Default)]
pub struct RuntimeContextState {
    loaded_message_ids: Vec<i64>,
    sealed_after_message_ids: HashSet<i64>,
    active_tool_histories: Vec<ActiveToolHistory>,
    assistant_responses: Vec<AssistantResponseHistory>,
}

impl RuntimeContextState {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// 同步数据库窗口；只有窗口淘汰或删除记录时才放弃原有分块边界。
    pub fn reconcile_message_ids(&mut self, message_ids: &[i64]) -> Result<bool> {
        if message_ids.windows(2).any(|ids| ids[0] >= ids[1]) {
            anyhow::bail!("数据库聊天窗口的消息 ID 不是严格递增顺序");
        }

        let rebuilt = !self.loaded_message_ids.is_empty()
            && !message_ids.starts_with(&self.loaded_message_ids);
        let visible_ids = message_ids.iter().copied().collect::<HashSet<_>>();
        if rebuilt {
            self.sealed_after_message_ids.clear();
            self.active_tool_histories.retain(|history| {
                history
                    .after_message_id
                    .is_some_and(|message_id| visible_ids.contains(&message_id))
            });
        }

        for history in &mut self.active_tool_histories {
            history.retain_visible_messages(&visible_ids);
        }
        // 回复的任一气泡被删除或淘汰时回退数据库正文，避免重新引入窗口外的内容。
        self.assistant_responses.retain(|response| {
            response
                .message_ids
                .iter()
                .all(|id| visible_ids.contains(id))
        });
        self.loaded_message_ids.clear();
        self.loaded_message_ids.extend_from_slice(message_ids);
        self.validate()?;
        Ok(rebuilt)
    }

    pub fn seal_current_tail(&mut self) {
        if let Some(message_id) = self.loaded_message_ids.last().copied() {
            self.sealed_after_message_ids.insert(message_id);
        }
    }

    pub fn is_sealed_after(&self, message_id: i64) -> bool {
        self.sealed_after_message_ids.contains(&message_id)
    }

    pub fn active_tool_histories(&self) -> &[ActiveToolHistory] {
        &self.active_tool_histories
    }

    pub fn push_tool_history(&mut self, history: ActiveToolHistory) -> Result<()> {
        self.active_tool_histories.push(history);
        self.validate()
    }

    pub fn remember_assistant_response(
        &mut self,
        assistant: ToolChatMessage,
        message_ids: Vec<i64>,
    ) {
        if message_ids.is_empty() || !has_replayable_response(&assistant) {
            return;
        }
        if !matches!(
            &assistant,
            ToolChatMessage::Assistant { tool_calls, .. } if tool_calls.is_empty()
        ) {
            return;
        }
        self.assistant_responses.push(AssistantResponseHistory {
            assistant,
            message_ids,
        });
    }

    /// 原始回复在第一个气泡的位置回传，其余气泡跳过，避免重复回传同一响应。
    pub fn append_assistant_response(
        &self,
        message_id: i64,
        messages: &mut Vec<ToolChatMessage>,
    ) -> bool {
        let Some(response) = self
            .assistant_responses
            .iter()
            .find(|response| response.message_ids.contains(&message_id))
        else {
            return false;
        };
        if response.message_ids.first() == Some(&message_id) {
            messages.push(response.assistant.clone());
        }
        true
    }

    /// 对话结束后清理工具轮次；已发送普通回复的协议载荷随聊天窗口保留。
    pub fn compact_finished_conversation(&mut self) -> usize {
        let removed = self.active_tool_histories.len();
        self.active_tool_histories.clear();
        removed
    }

    fn validate(&self) -> Result<()> {
        let loaded_ids = self
            .loaded_message_ids
            .iter()
            .copied()
            .collect::<HashSet<_>>();
        if self
            .sealed_after_message_ids
            .iter()
            .any(|message_id| !loaded_ids.contains(message_id))
        {
            anyhow::bail!("内存上下文包含已经离开窗口的分块边界");
        }

        let mut suppressed_ids = HashSet::new();
        for history in &self.active_tool_histories {
            history.validate()?;
            if let Some(anchor) = history.after_message_id {
                if !loaded_ids.contains(&anchor) {
                    anyhow::bail!("内存工具历史的上下文锚点已经离开窗口");
                }
            }
            for message_id in &history.suppressed_message_ids {
                if !suppressed_ids.insert(*message_id) {
                    anyhow::bail!("同一条可见消息被多个工具历史重复占用");
                }
            }
        }
        Ok(())
    }
}
