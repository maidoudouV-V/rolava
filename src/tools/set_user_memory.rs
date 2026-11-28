use anyhow::Result;
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};

use super::{parse_arguments, Tool, ToolContext, ToolOutput};

const DESCRIPTION: &str = r#"更新指定群友或好友的长期个人记忆（整篇覆写）。
有值得长期保留的新信息，或需要纠正、删除旧记忆时调用：如对方的名字外号、相处偏好与避雷点、长期背景，或用户明确要求记住的资料。
严禁写入：带具体时间的提醒/待办（应使用定时任务工具）、一次性日常琐事、明显玩梗或吹牛。
content 参考格式（只写已知信息，不强行填入未知内容）：
[其他称呼]
- 真名、常用外号、游戏ID、（不重复记录当前系统已显示的 QQ 昵称和群名片）

[相处方式]
- 怎么叫他、聊天习惯

[关于他]
- 要求记住的资料、长期背景与喜好
"#;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetUserMemoryArgs {
    pub user_id: String,
    pub content: String,
}

pub struct SetUserMemoryTool;

#[async_trait]
impl Tool for SetUserMemoryTool {
    fn name(&self) -> &'static str {
        "set_user_memory"
    }

    fn description(&self) -> &'static str {
        DESCRIPTION
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "user_id": {
                    "type": "string",
                    "description": "最近活跃用户中显示的真实 QQ 号",
                    "minLength": 1
                },
                "content": {
                    "type": "string",
                    "description": "会替换该用户的全部记忆。更新时保留仍有效的内容、删去已被纠正的旧内容，并在字数限制内精简整理，最多 500 个字符；传入空字符串会清空全部个人记忆",
                    "maxLength": crate::memory::MAX_USER_MEMORY_CONTENT_CHARS
                }
            },
            "required": ["user_id", "content"],
            "additionalProperties": false
        })
    }

    async fn execute(&self, context: &ToolContext, arguments: &str) -> Result<ToolOutput> {
        let arguments: SetUserMemoryArgs = parse_arguments(self.name(), arguments)?;
        let result = context
            .conversation
            .user_memory
            .set_memory(&arguments.user_id, &arguments.content)?;
        Ok(ToolOutput::text(result))
    }
}
