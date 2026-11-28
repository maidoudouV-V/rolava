mod chat_completions;
pub mod gemini;
pub mod openai_compatible;
pub mod openai_responses;
pub mod openrouter;
use crate::tools::{ToolCall, ToolDefinition, ToolResult};
use anyhow::Result;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// 每个模型可配置的请求体附加字段，合并到 Provider 生成的 JSON 顶层。
#[derive(Clone, Default)]
pub struct ExtraBody(Map<String, Value>);

impl ExtraBody {
    pub fn parse(text: &str) -> Result<Self> {
        if text.trim().is_empty() {
            return Ok(Self::default());
        }
        let Value::Object(fields) = serde_json::from_str(text)
            .map_err(|error| anyhow::anyhow!("请求附加字段不是有效 JSON：{}", error))?
        else {
            anyhow::bail!("请求附加字段必须是 JSON 对象");
        };
        const PROTECTED: &[&str] = &[
            "model",
            "messages",
            "input",
            "contents",
            "systemInstruction",
            "generationConfig",
            "tools",
            "tool_choice",
            "session_id",
            "prompt_cache_key",
            "store",
            "include",
            "web_search_options",
            "stream",
            "max_tokens",
            "max_completion_tokens",
            "max_output_tokens",
            "reasoning",
            "reasoning_effort",
            "response_format",
        ];
        if let Some(key) = fields.keys().find(|key| PROTECTED.contains(&key.as_str())) {
            anyhow::bail!("请求附加字段不能覆盖程序管理的字段：{}", key);
        }
        if let Some((key, _)) = fields
            .iter()
            .find(|(_, value)| !value.is_string() && !value.is_number())
        {
            anyhow::bail!("请求附加字段 {} 的值只能是字符串或数字", key);
        }
        Ok(Self(fields))
    }

    pub fn merge(&self, body: impl Serialize) -> Result<Value> {
        let mut body = serde_json::to_value(body)?;
        let Some(fields) = body.as_object_mut() else {
            anyhow::bail!("Provider 请求体必须是 JSON 对象");
        };
        for (key, value) in &self.0 {
            if fields.contains_key(key) {
                anyhow::bail!("请求附加字段不能覆盖程序生成的字段：{}", key);
            }
            fields.insert(key.clone(), value.clone());
        }
        Ok(body)
    }
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub enum MessageRole {
    System,
    User,
    Assistant,
}

#[derive(Serialize, Debug, Clone)]
pub struct ContextMessage {
    pub role: MessageRole,
    pub content: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ChatUsage {
    /// 本次请求输入消耗的 token 总数。
    pub prompt_tokens: Option<u64>,
    /// 本次请求输出消耗的 token 总数，包含供应商报告的思考用量。
    pub completion_tokens: Option<u64>,
    /// 本次请求总共消耗的 token 数。
    pub total_tokens: Option<u64>,
    /// 输入中从缓存读取的 token 数，未返回时为空。
    pub cached_tokens: Option<u64>,
}

impl ChatUsage {
    /// Chat Completions 的缓存和推理明细已包含在输入、输出总量中，不重复相加。
    pub(crate) fn from_chat_completions(raw: &Value) -> Option<Self> {
        let usage = raw.get("usage")?.as_object()?;
        Some(Self {
            prompt_tokens: usage.get("prompt_tokens").and_then(Value::as_u64),
            completion_tokens: usage.get("completion_tokens").and_then(Value::as_u64),
            total_tokens: usage.get("total_tokens").and_then(Value::as_u64),
            cached_tokens: usage
                .get("prompt_tokens_details")
                .and_then(|details| details.get("cached_tokens"))
                .and_then(Value::as_u64),
        })
    }

    /// Responses 的缓存明细包含在输入总量中，输出总量已包含推理用量。
    pub(crate) fn from_responses(raw: &Value) -> Option<Self> {
        let usage = raw.get("usage")?.as_object()?;
        Some(Self {
            prompt_tokens: usage.get("input_tokens").and_then(Value::as_u64),
            completion_tokens: usage.get("output_tokens").and_then(Value::as_u64),
            total_tokens: usage.get("total_tokens").and_then(Value::as_u64),
            cached_tokens: usage
                .get("input_tokens_details")
                .and_then(|details| details.get("cached_tokens"))
                .and_then(Value::as_u64),
        })
    }

    pub(crate) fn from_gemini(raw: &Value) -> Option<Self> {
        let usage = raw.get("usageMetadata")?.as_object()?;
        let prompt_tokens = usage.get("promptTokenCount").and_then(Value::as_u64);
        let thoughts = usage.get("thoughtsTokenCount").and_then(Value::as_u64);
        let completion_tokens = usage
            .get("candidatesTokenCount")
            .and_then(Value::as_u64)
            .or_else(|| thoughts.map(|_| 0))
            .and_then(|candidates| candidates.checked_add(thoughts.unwrap_or(0)));
        // Gemini 的缓存计数是隐式 presence 的整数，ProtoJSON 会省略值为 0 的字段。
        // 仅在已返回输入用量且缓存字段缺省时归为 0；无用量或无效字段仍保留为空。
        let cached_tokens = match usage.get("cachedContentTokenCount") {
            Some(value) => value.as_u64(),
            None => prompt_tokens.map(|_| 0),
        };
        Some(Self {
            prompt_tokens,
            completion_tokens,
            total_tokens: usage.get("totalTokenCount").and_then(Value::as_u64),
            cached_tokens,
        })
    }
}

/// 工具调用下一轮需要原样回传的推理载荷。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum ReasoningPayload {
    Text(String),
    Structured(Value),
}

/// 推理信息分为日志展示文本和协议回传载荷，避免展示转换破坏原始数据。
#[derive(Debug, Clone, Default)]
pub struct ReasoningState {
    pub display_text: Option<String>,
    pub replay: Option<ReasoningPayload>,
}

/// 为 AI 请求统一设置超时；0 表示不限时，重试及响应校验仍由调用方负责。
pub(crate) async fn run_ai_request_with_timeout<T>(
    timeout_seconds: u64,
    request_name: &str,
    request: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    if timeout_seconds == 0 {
        return request.await;
    }
    match tokio::time::timeout(std::time::Duration::from_secs(timeout_seconds), request).await {
        Ok(result) => result,
        Err(_) => anyhow::bail!("{}超时，超过 {} 秒", request_name, timeout_seconds),
    }
}

/// 支持 function tools 的通用对话消息。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "lowercase")]
pub enum ToolChatMessage {
    System {
        content: String,
    },
    User {
        content: ToolChatUserContent,
    },
    Assistant {
        content: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reasoning: Option<ReasoningPayload>,
        tool_calls: Vec<ToolCall>,
    },
    Tool {
        tool_call_id: String,
        content: String,
    },
}

/// 用户消息始终按原始顺序保存内容块，Provider 再决定序列化为字符串或数组。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ToolChatUserContent(Vec<ToolChatContentPart>);

impl ToolChatUserContent {
    pub fn text(content: impl Into<String>) -> Self {
        Self(vec![ToolChatContentPart::Text {
            text: content.into(),
        }])
    }

    pub fn from_parts(parts: Vec<ToolChatContentPart>) -> Self {
        Self(parts)
    }

    /// 追加文本时合并相邻文本片段，避免请求结构无意义膨胀。
    pub fn push_text(&mut self, text: &str) {
        match self.0.last_mut() {
            Some(ToolChatContentPart::Text { text: content }) => content.push_str(text),
            _ => self.0.push(ToolChatContentPart::Text {
                text: text.to_string(),
            }),
        }
    }

    pub fn push_image(&mut self, data_url: String) {
        self.0.push(ToolChatContentPart::Image { data_url });
    }

    /// 纯文本消息在兼容接口中仍使用字符串格式，避免强制要求多模态数组支持。
    pub fn as_text(&self) -> Option<&str> {
        match self.0.as_slice() {
            [ToolChatContentPart::Text { text }] => Some(text),
            _ => None,
        }
    }

    pub fn parts(&self) -> &[ToolChatContentPart] {
        &self.0
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToolChatContentPart {
    Text { text: String },
    Image { data_url: String },
}

impl From<&ContextMessage> for ToolChatMessage {
    fn from(message: &ContextMessage) -> Self {
        match &message.role {
            MessageRole::System => Self::System {
                content: message.content.clone(),
            },
            MessageRole::User => Self::User {
                content: ToolChatUserContent::text(message.content.clone()),
            },
            MessageRole::Assistant => Self::Assistant {
                content: Some(message.content.clone()),
                reasoning: None,
                tool_calls: Vec::new(),
            },
        }
    }
}

impl From<&ToolResult> for ToolChatMessage {
    fn from(result: &ToolResult) -> Self {
        Self::Tool {
            tool_call_id: result.tool_call_id.clone(),
            content: result.content.clone(),
        }
    }
}

/// 一次支持 tools 的模型响应。
#[derive(Debug, Clone)]
pub struct ToolChatResponse {
    pub content: Option<String>,
    pub reasoning: ReasoningState,
    pub tool_calls: Vec<ToolCall>,
    pub finish_reason: Option<String>,
    pub id: Option<String>,
    pub model: Option<String>,
    pub usage: Option<ChatUsage>,
    pub raw_response: Value,
}

impl ToolChatResponse {
    /// 构造下一次请求需要原样回传的 assistant 消息。
    pub fn assistant_message(&self) -> ToolChatMessage {
        ToolChatMessage::Assistant {
            content: self.content.clone(),
            reasoning: self.reasoning.replay.clone(),
            tool_calls: self.tool_calls.clone(),
        }
    }
}

// ========== 通用 Provider Trait ==========
#[async_trait]
pub trait AIProvider {
    /// 支持统计的供应商在实际请求入口使用此记录器。
    fn set_request_recorder(&mut self, _recorder: crate::request_statistics::RequestRecorder) {}

    /// 统一的聊天请求。tools 为空时是普通文本请求，非空时允许模型返回工具调用。
    async fn chat_completions(
        &self,
        messages: &[ToolChatMessage],
        tools: &[ToolDefinition],
    ) -> Result<ToolChatResponse>;

    /// 带会话标识的聊天请求。支持该参数的 Provider 可借此保持同一上游会话的缓存粘性。
    async fn chat_completions_with_session(
        &self,
        messages: &[ToolChatMessage],
        tools: &[ToolDefinition],
        _session_id: Option<&str>,
    ) -> Result<ToolChatResponse> {
        self.chat_completions(messages, tools).await
    }

    async fn describe_image(&self, _image_data_url: &str, _prompt: &str) -> Result<String> {
        anyhow::bail!("当前服务商不支持图片描述")
    }

    async fn web_search(&self, _query: &str) -> Result<String> {
        anyhow::bail!("当前服务商不支持联网搜索")
    }
}

/// 将不含工具历史的统一消息转换给尚未实现 tools 的 Provider 使用。
pub(crate) fn context_messages_without_tools(
    messages: &[ToolChatMessage],
) -> Result<Vec<ContextMessage>> {
    messages
        .iter()
        .map(|message| match message {
            ToolChatMessage::System { content } => Ok(ContextMessage {
                role: MessageRole::System,
                content: content.clone(),
            }),
            ToolChatMessage::User { content } => {
                let content = content
                    .as_text()
                    .ok_or_else(|| anyhow::anyhow!("当前服务商尚未支持多模态用户消息"))?;
                Ok(ContextMessage {
                    role: MessageRole::User,
                    content: content.to_string(),
                })
            }
            ToolChatMessage::Assistant {
                content,
                tool_calls,
                ..
            } if tool_calls.is_empty() => Ok(ContextMessage {
                role: MessageRole::Assistant,
                content: content
                    .clone()
                    .ok_or_else(|| anyhow::anyhow!("普通 assistant 消息缺少 content"))?,
            }),
            ToolChatMessage::Assistant { .. } | ToolChatMessage::Tool { .. } => {
                anyhow::bail!("当前服务商尚未支持工具调用历史")
            }
        })
        .collect()
}
