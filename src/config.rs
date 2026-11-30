use crate::ai_provider::{
    gemini::GeminiProvider, openai_compatible::OpenAICompatibleProvider,
    openai_responses::OpenAIResponsesProvider, openrouter::OpenRouterProvider, AIProvider,
    ExtraBody,
};
use crate::tools::ToolRegistry;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

const DEFAULT_AI_REQUEST_RETRY_COUNT: u32 = 1;
const DEFAULT_AI_REQUEST_TIMEOUT_SECONDS: u64 = 0;
const DEFAULT_VISION_IMAGE_MESSAGE_WINDOW: usize = 10;
const DEFAULT_STARTUP_HISTORY_FETCH_COUNT: u32 = 99;
pub(crate) const MAX_HISTORY_MESSAGES: u32 = 999;
pub(crate) const MAX_HISTORY_SUMMARY_DAYS: u16 = 30;

#[derive(Deserialize, Debug)]
struct TomlConfig {
    /// 应用相关配置
    app: AppSection,
    /// 服务监听与 OneBot 通信配置
    server: ServerSection,
    /// AI 服务商配置列表
    providers: Vec<ProviderConfig>,
    /// AI 模型配置列表
    models: Vec<ModelConfig>,
    /// 日志配置。
    #[serde(default)]
    logging: LoggingSection,
    /// 管理后台认证配置。
    #[serde(default)]
    admin: AdminSection,
    /// 按 Skill 分组、传递给 Skill 子进程的环境变量；值不会通过管理 API 回显。
    #[serde(default)]
    skill_environment: SkillEnvironmentGroups,
}

fn parse_toml_config(text: &str) -> Result<TomlConfig> {
    let mut document: toml::Value = toml::from_str(text)?;
    if let Some(app) = document.get_mut("app").and_then(toml::Value::as_table_mut) {
        if let Some(shared_limit) = app.remove("max_history_messages") {
            app.entry("group_max_history_messages")
                .or_insert_with(|| shared_limit.clone());
            app.entry("direct_max_history_messages")
                .or_insert(shared_limit);
        }
    }
    Ok(document.try_into()?)
}

#[derive(Deserialize, Debug, Default)]
pub struct AdminSection {
    /// 管理 API 使用的 bearer token；空值会在启动时自动生成。
    pub token: String,
}

#[derive(Deserialize, Serialize, Debug, Clone, Copy, Default)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Error,
    Warn,
    #[default]
    Info,
    Debug,
    Trace,
}

impl LogLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warn => "warn",
            Self::Info => "info",
            Self::Debug => "debug",
            Self::Trace => "trace",
        }
    }
}

#[derive(Deserialize, Debug, Default)]
pub struct LoggingSection {
    /// 应用日志级别，可选 error、warn、info、debug 或 trace。
    #[serde(default)]
    pub level: LogLevel,
}

#[derive(Deserialize, Debug)]
pub struct AppSection {
    /// 模板目录路径
    pub prompt_dir: String,
    /// 明确启用并加载到主模型上下文的 Skill 名称；未列出的 Skill 默认关闭。
    #[serde(default)]
    pub enabled_skills: Vec<String>,
    /// 群聊发送给模型的最大历史消息数。
    pub group_max_history_messages: u32,
    /// 私聊发送给模型的最大历史消息数。
    pub direct_max_history_messages: u32,
    /// 是否生成并使用历史摘要；默认关闭，重启后生效。
    #[serde(default)]
    pub history_summary_enabled: bool,
    /// 从原始消息窗口最早日期向前读取摘要的天数，包含该日期，默认 30 天。
    #[serde(default = "default_history_summary_days")]
    pub history_summary_days: u16,
    /// 程序启动时为每个群回填的最近历史消息数；0 表示关闭回填。
    #[serde(default = "default_startup_history_fetch_count")]
    pub startup_history_fetch_count: u32,
    /// 主模型请求中允许附带原始图片的最近正文消息数；0 表示不附带原图。
    #[serde(default = "default_vision_image_message_window")]
    pub vision_image_message_window: usize,
    /// 默认聊天模型名称
    pub chat_model_name: String,
    /// 消息过滤模型名称。
    pub filter_model_name: String,
    /// 联网搜索模型名称。
    pub web_search_model_name: String,
    /// 后台图片描述模型名称；为空时关闭图片描述功能。
    pub visual_model_name: String,
    /// AI 请求失败后的额外重试次数；1 表示最多尝试 2 次。
    #[serde(default = "default_ai_request_retry_count")]
    pub ai_request_retry_count: u32,
    /// AI 单次请求总超时时间，单位秒；0 表示不设置超时。
    #[serde(default = "default_ai_request_timeout_seconds")]
    pub ai_request_timeout_seconds: u64,
    /// 启用的可选模块列表；定时任务等固定能力不需要写入。
    pub enabled_actions: Vec<String>,
    /// 私聊白名单 QQ 号，空数组表示放行所有私聊。
    pub direct_whitelist: Vec<String>,
    /// 群聊白名单群号，空数组表示放行所有群聊。
    pub group_whitelist: Vec<String>,
    /// 命令执行账号白名单；空数组表示所有账号都不能执行命令。
    #[serde(default)]
    pub command_whitelist: Vec<String>,
    /// 模拟回复时总随机等待的最大秒数。
    pub reply_delay_random_max_secs: f64,
}

impl AppSection {
    pub fn ai_request_max_attempts(&self) -> u32 {
        self.ai_request_retry_count.saturating_add(1).max(1)
    }
}

pub fn render_module_sections(template: &str, enabled_modules: &[String]) -> Result<String> {
    render_prompt_sections(
        template,
        &[
            (
                "memory",
                enabled_modules.iter().any(|name| name.trim() == "memory"),
            ),
            (
                "agent_web_search",
                enabled_modules
                    .iter()
                    .any(|name| name.trim() == "agent_web_search"),
            ),
        ],
    )
}

/// 按显式条件块裁剪模板；未在本阶段求值的条件保留，所有标记均校验配对。
pub fn render_prompt_sections(template: &str, conditions: &[(&str, bool)]) -> Result<String> {
    let mut output = String::new();
    let mut stack = Vec::<(&str, bool, bool)>::new();
    let mut remaining = template;
    let mut visible = true;
    while let Some(start) = remaining.find("{{") {
        if visible {
            output.push_str(&remaining[..start]);
        }
        let token_start = &remaining[start..];
        let end = token_start
            .find("}}")
            .ok_or_else(|| anyhow::anyhow!("提示词标记缺少结束符：{}", token_start))?;
        let token = &token_start[2..end];
        let raw = &token_start[..end + 2];
        if let Some(name) = token.strip_prefix('#') {
            if ![
                "memory",
                "group_memory",
                "group_conversation",
                "direct_conversation",
                "agent_web_search",
                "unread",
            ]
            .contains(&name)
            {
                anyhow::bail!("未知提示词条件：{}", name);
            }
            let value = conditions
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| *value);
            if visible && value.is_none() {
                output.push_str(raw);
            }
            stack.push((name, visible, value.is_none()));
            visible &= value.unwrap_or(true);
        } else if let Some(name) = token.strip_prefix('/') {
            let (opened, parent_visible, preserve) = stack
                .pop()
                .ok_or_else(|| anyhow::anyhow!("提示词条件缺少开始标记：{}", name))?;
            if opened != name {
                anyhow::bail!("提示词条件标记不匹配：{} / {}", opened, name);
            }
            visible = parent_visible;
            if visible && preserve {
                output.push_str(raw);
            }
        } else if visible {
            output.push_str(raw);
        }
        remaining = &token_start[end + 2..];
    }
    if let Some((name, _, _)) = stack.last() {
        anyhow::bail!("提示词条件缺少结束标记：{}", name);
    }
    if visible {
        output.push_str(remaining);
    }
    Ok(output)
}

pub fn default_history_summary_days() -> u16 {
    MAX_HISTORY_SUMMARY_DAYS
}

fn default_ai_request_retry_count() -> u32 {
    DEFAULT_AI_REQUEST_RETRY_COUNT
}

fn default_ai_request_timeout_seconds() -> u64 {
    DEFAULT_AI_REQUEST_TIMEOUT_SECONDS
}

fn default_vision_image_message_window() -> usize {
    DEFAULT_VISION_IMAGE_MESSAGE_WINDOW
}

fn default_startup_history_fetch_count() -> u32 {
    DEFAULT_STARTUP_HISTORY_FETCH_COUNT
}

#[derive(Deserialize, Debug)]
pub struct ServerSection {
    /// 本服务监听地址
    pub server_host: String,
    /// 本服务监听端口
    pub server_port: u16,
    /// OneBot HTTP 上报签名密钥
    pub server_token: String,
    /// OneBot 服务地址
    pub onebot_api: String,
    /// OneBot 访问密钥
    pub onebot_token: String,
}

#[derive(Deserialize, Serialize, Debug, Clone)]
pub struct ProviderConfig {
    /// 服务商名称，用作唯一标识
    pub name: String,
    /// 服务商类型，如 openai_compatible、openai_responses、gemini 或 openrouter
    pub r#type: String,
    /// 服务商访问密钥
    pub key: String,
    /// 服务商接口基础地址
    pub base_url: String,
}

#[derive(Deserialize, Serialize, Debug, Clone)]
pub struct ModelConfig {
    /// 模型配置名称，用作应用内唯一标识
    pub name: String,
    /// 模型使用的服务商配置名称
    pub provider: String,
    /// 远端 API 接受的模型 ID
    pub model: String,
    /// 最大输出 token 数；未配置时使用供应商或模型默认值。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<i32>,
    /// 推理强度；auto 表示不指定，由供应商或模型自动决定。
    #[serde(default = "default_reasoning_effort")]
    pub reasoning_effort: String,
    /// 是否启用模型的图像输入能力；未配置时默认禁用。
    #[serde(default)]
    pub vision: ModelFeatureState,
    /// 请求体的额外字段，仅支持字符串或数字值；空值表示不添加。
    #[serde(default)]
    pub extra_body: String,
}

fn default_reasoning_effort() -> String {
    "auto".to_string()
}

#[derive(Deserialize, Serialize, Debug, Clone, Copy, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ModelFeatureState {
    Enable,
    #[default]
    Disable,
}

impl ModelFeatureState {
    pub fn is_enabled(self) -> bool {
        self == Self::Enable
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Enable => "enable",
            Self::Disable => "disable",
        }
    }
}

/// 模型配置声明的输入与工具能力，不代表 Provider 会自动探测能力。
#[derive(Debug, Clone, Copy, Default)]
pub struct ModelCapabilities {
    pub vision: ModelFeatureState,
}

pub struct AppConfig {
    /// 应用相关配置
    pub app: AppSection,
    /// 服务监听与 OneBot 通信配置
    pub server: ServerSection,
    /// 按模型配置名称索引的 AI 模型实例
    pub ai_models: HashMap<String, Box<dyn AIProvider + Send + Sync>>,
    /// 原始 Provider 配置，供管理后台编辑和重新写入。
    pub providers: Vec<ProviderConfig>,
    /// 原始模型配置，供管理后台编辑和重新写入。
    pub models: Vec<ModelConfig>,
    /// 按模型配置名称索引的能力声明。
    pub model_capabilities: HashMap<String, ModelCapabilities>,
    /// 提示词配置
    pub prompt_config: PromptConfig,
    pub skills: crate::skills::SkillCatalog,
    /// 日志输出配置。
    pub logging: LoggingSection,
    /// 管理后台认证配置。
    pub admin: AdminSection,
    /// worker 启动时注入、由 Skill 子进程继承的环境变量。
    pub skill_environment: BTreeMap<String, String>,
    pub skill_environment_groups: SkillEnvironmentGroups,
    /// QQ 经典表情 ID 到名称的映射。
    pub face_id_map: HashMap<String, String>,
}

impl AppConfig {
    pub fn new(config_path: &str) -> Result<Self> {
        let config_path = Path::new(config_path);
        let toml_str = std::fs::read_to_string(config_path).with_context(|| {
            format!(
                "读取主配置文件失败：{}",
                diagnostic_path(config_path).display()
            )
        })?;
        let TomlConfig {
            mut app,
            server,
            providers,
            models,
            logging,
            admin,
            skill_environment: skill_environment_groups,
        } = parse_toml_config(&toml_str).with_context(|| {
            format!(
                "解析主配置文件失败：{}",
                diagnostic_path(config_path).display()
            )
        })?;

        if app.group_max_history_messages == 0 || app.direct_max_history_messages == 0 {
            anyhow::bail!("群聊和私聊历史消息数必须大于 0");
        }
        if app.startup_history_fetch_count > MAX_HISTORY_MESSAGES {
            anyhow::bail!("每群启动历史消息数不能超过 {}", MAX_HISTORY_MESSAGES);
        }
        app.group_max_history_messages = app.group_max_history_messages.min(MAX_HISTORY_MESSAGES);
        app.direct_max_history_messages = app.direct_max_history_messages.min(MAX_HISTORY_MESSAGES);
        app.vision_image_message_window = app
            .vision_image_message_window
            .min(MAX_HISTORY_MESSAGES as usize);
        app.history_summary_days = app.history_summary_days.clamp(1, MAX_HISTORY_SUMMARY_DAYS);
        validate_skill_environment_groups(&skill_environment_groups)?;
        let skill_environment = skill_environment_groups
            .values()
            .flat_map(|variables| variables.iter())
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();

        // 定时任务现为固定能力，忽略旧配置中的开关项。
        app.enabled_actions
            .retain(|name| name.trim() != "scheduled_tasks");
        let enabled_tools = app
            .enabled_actions
            .iter()
            .map(|name| name.trim())
            .collect::<HashSet<_>>();
        if enabled_tools.len() != app.enabled_actions.len() {
            anyhow::bail!("启用的可选模块不能为空或重复");
        }
        if let Some(name) = enabled_tools
            .iter()
            .find(|name| !ToolRegistry::is_optional_tool(name))
        {
            anyhow::bail!("未知的可选模块：{}", name);
        }
        if enabled_tools.contains("agent_web_search") && app.web_search_model_name.trim().is_empty()
        {
            anyhow::bail!("启用网络搜索前必须配置联网搜索模型");
        }

        let mut provider_configs = HashMap::new();
        for provider_config in &providers {
            let provider_name = provider_config.name.clone();
            if provider_configs
                .insert(provider_name.clone(), provider_config.clone())
                .is_some()
            {
                anyhow::bail!("服务商配置名称重复：{}", provider_name);
            }
        }

        let mut ai_models = HashMap::<String, Box<dyn AIProvider + Send + Sync>>::new();
        let mut model_capabilities = HashMap::new();
        for model_config in &models {
            model_capabilities.insert(
                model_config.name.clone(),
                ModelCapabilities {
                    vision: model_config.vision,
                },
            );
            let provider_config =
                provider_configs
                    .get(&model_config.provider)
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "模型配置 {} 引用了不存在的服务商：{}",
                            model_config.name,
                            model_config.provider
                        )
                    })?;
            let extra_body = ExtraBody::parse(&model_config.extra_body)
                .with_context(|| format!("模型 {} 的请求附加字段无效", model_config.name))?;
            let model: Box<dyn AIProvider + Send + Sync> = match provider_config.r#type.as_str() {
                "openai_compatible" => Box::new(
                    OpenAICompatibleProvider::new(
                        provider_config.key.clone(),
                        provider_config.base_url.clone(),
                        model_config.model.clone(),
                        model_config.max_tokens,
                        model_config.reasoning_effort.clone(),
                    )
                    .with_extra_body(extra_body),
                ),
                "openai_responses" => Box::new(
                    OpenAIResponsesProvider::new(
                        provider_config.key.clone(),
                        provider_config.base_url.clone(),
                        model_config.model.clone(),
                        model_config.max_tokens,
                        model_config.reasoning_effort.clone(),
                    )
                    .with_extra_body(extra_body),
                ),
                "openrouter" => Box::new(
                    OpenRouterProvider::new(
                        provider_config.key.clone(),
                        provider_config.base_url.clone(),
                        model_config.model.clone(),
                        model_config.max_tokens,
                        model_config.reasoning_effort.clone(),
                    )
                    .with_extra_body(extra_body),
                ),
                "gemini" => Box::new(
                    GeminiProvider::new(
                        provider_config.key.clone(),
                        provider_config.base_url.clone(),
                        model_config.model.clone(),
                        model_config.max_tokens,
                        model_config.reasoning_effort.clone(),
                    )
                    .with_extra_body(extra_body),
                ),
                _ => {
                    return Err(anyhow::anyhow!(
                        "不支持的服务商类型：{}",
                        provider_config.r#type
                    ))
                }
            };
            let model_name = model_config.name.clone();
            if ai_models.insert(model_name.clone(), model).is_some() {
                anyhow::bail!("模型配置名称重复：{}", model_name);
            }
        }

        for (purpose, model_name) in [
            ("聊天", &app.chat_model_name),
            ("消息过滤", &app.filter_model_name),
            ("联网搜索", &app.web_search_model_name),
            ("图像识别", &app.visual_model_name),
        ] {
            if !model_name.trim().is_empty() && !ai_models.contains_key(model_name) {
                anyhow::bail!("{}模型配置不存在：{}", purpose, model_name);
            }
        }

        let prompt_dir = Self::resolve_configured_path(config_path, &app.prompt_dir);
        let skills_dir = Path::new(crate::skills::DIRECTORY_NAME);
        let mut skills = crate::skills::SkillCatalog::discover(skills_dir)?;
        let discovered_skill_count = skills.len();
        // 配置只保留本地仍然存在的唯一名称，避免已删除或改名的 Skill 继续显示为启用。
        let mut seen_skills = HashSet::new();
        app.enabled_skills = app
            .enabled_skills
            .into_iter()
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty() && skills.get(name).is_some())
            .filter(|name| seen_skills.insert(name.clone()))
            .collect();
        skills.retain_enabled(&app.enabled_skills);
        tracing::info!(
            directory = %skills_dir.display(),
            discovered = discovered_skill_count,
            enabled = skills.len(),
            "Skill 元数据加载完成"
        );
        let mut prompt_config = PromptConfig::new(&prompt_dir)?;
        prompt_config.system_prompt =
            render_module_sections(&prompt_config.system_prompt, &app.enabled_actions)
                .context("system.md 条件标记错误")?;
        // Skill 清单只包含启动时发现的元数据和虚拟入口路径，正文由模型按需读取。
        let skill_list = skills.render_prompt_list();
        prompt_config.system_prompt =
            render_prompt_template(&prompt_config.system_prompt, &[("skills", &skill_list)]);
        prompt_config.instruction_prompt =
            render_module_sections(&prompt_config.instruction_prompt, &app.enabled_actions)
                .context("instruction.md 条件标记错误")?;
        // 表情映射与主配置放在同一目录，启动时加载一次供所有消息转换复用。
        let face_id_map_path = config_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("face_id_map.json");
        let face_id_map_text = fs::read_to_string(&face_id_map_path).with_context(|| {
            format!(
                "读取 QQ 表情映射失败：{}",
                face_id_map_path.to_string_lossy()
            )
        })?;
        let face_id_map = serde_json::from_str(&face_id_map_text).with_context(|| {
            format!(
                "解析 QQ 表情映射失败：{}",
                face_id_map_path.to_string_lossy()
            )
        })?;
        Ok(AppConfig {
            app,
            server,
            ai_models,
            providers,
            models,
            model_capabilities,
            prompt_config,
            skills,
            logging,
            admin,
            skill_environment,
            skill_environment_groups,
            face_id_map,
        })
    }

    pub fn chat_model_supports_vision(&self) -> bool {
        self.model_capabilities
            .get(&self.app.chat_model_name)
            .is_some_and(|capabilities| capabilities.vision.is_enabled())
    }

    /// worker 每次启动时设置一次，后续 Node 等 Skill 子进程会自动继承这些值。
    pub fn apply_skill_environment(&self) {
        for (name, value) in &self.skill_environment {
            std::env::set_var(name, value);
        }
    }

    /// 相对路径优先相对当前工作目录，管理后台候选配置位于临时文件时也能保持原语义。
    fn resolve_configured_path(config_path: &Path, configured_path: &str) -> PathBuf {
        let path = Path::new(configured_path);
        if path.is_absolute() || path.exists() {
            return path.to_path_buf();
        }
        config_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(path)
    }
}

pub(crate) fn validate_skill_environment(environment: &BTreeMap<String, String>) -> Result<()> {
    const MAX_VARIABLES: usize = 100;
    const MAX_NAME_CHARS: usize = 128;
    const MAX_VALUE_BYTES: usize = 16 * 1024;

    if environment.len() > MAX_VARIABLES {
        anyhow::bail!("Skill 环境变量不能超过 {MAX_VARIABLES} 个");
    }
    for (name, value) in environment {
        let mut chars = name.chars();
        if name.chars().count() > MAX_NAME_CHARS
            || !chars
                .next()
                .is_some_and(|character| character.is_ascii_alphabetic() || character == '_')
            || !chars.all(|character| character.is_ascii_alphanumeric() || character == '_')
        {
            anyhow::bail!(
                "Skill 环境变量名只能使用英文字母、数字和下划线，且不能以数字开头：{}",
                name
            );
        }
        if value.len() > MAX_VALUE_BYTES {
            anyhow::bail!("Skill 环境变量 {} 的值不能超过 16 KiB", name);
        }
        if value.contains('\0') {
            anyhow::bail!("Skill 环境变量 {} 的值不能包含空字节", name);
        }
    }
    Ok(())
}

pub type SkillEnvironmentGroups = BTreeMap<String, BTreeMap<String, String>>;

pub(crate) fn validate_skill_environment_groups(groups: &SkillEnvironmentGroups) -> Result<()> {
    let mut flattened = BTreeMap::new();
    for (skill, variables) in groups {
        if skill.is_empty()
            || skill.len() > 64
            || !skill.bytes().all(|character| {
                character.is_ascii_lowercase()
                    || character.is_ascii_digit()
                    || character == b'-'
                    || character == b'_'
            })
        {
            anyhow::bail!("Skill 环境变量分组名称无效：{}", skill);
        }
        for (name, value) in variables {
            if flattened.insert(name.clone(), value.clone()).is_some() {
                anyhow::bail!("Skill 环境变量名称不能跨分组重复：{}", name);
            }
        }
    }
    validate_skill_environment(&flattened)
}

pub struct PromptConfig {
    pub system_prompt: String,
    pub character_prompt: String,
    pub reply_rules_prompt: String,
    pub instruction_prompt: String,
    pub filter_prompt: String,
    pub image_description_prompt: String,
    pub web_search_agent_prompt: String,
    pub scheduled_task_prompt: String,
    pub scheduled_task_recovery_prompt: String,
    pub wait_for_reply_timeout_prompt: String,
    pub memory_review_prompt: String,
    pub chat_history_summary_prompt: String,
}
impl PromptConfig {
    pub fn new(prompt_dir: &Path) -> Result<Self> {
        let read_prompt = |relative_path: &str| {
            let path = prompt_dir.join(relative_path);
            fs::read_to_string(&path).with_context(|| {
                format!("读取提示词文件失败：{}", diagnostic_path(&path).display())
            })
        };
        let character_prompt = read_prompt("character.md")?;
        let filter_template = read_prompt("internal/filter.md")?;
        let new_config = Self {
            system_prompt: read_prompt("system.md")?,
            character_prompt: character_prompt.clone(),
            reply_rules_prompt: read_prompt("reply_rules.md")?,
            instruction_prompt: read_prompt("instruction.md")?,
            filter_prompt: filter_template.replace("{{character_prompt}}", character_prompt.trim()),
            image_description_prompt: read_prompt("internal/image_description.md")?,
            web_search_agent_prompt: read_prompt("internal/web_search_agent.md")?,
            scheduled_task_prompt: read_prompt("internal/scheduled_task.md")?,
            scheduled_task_recovery_prompt: read_prompt("internal/scheduled_task_recovery.md")?,
            wait_for_reply_timeout_prompt: read_prompt("internal/wait_for_reply_timeout.md")?,
            memory_review_prompt: read_prompt("internal/memory_review.md")?,
            chat_history_summary_prompt: read_prompt("internal/chat_history_summary.md")?,
        };
        Ok(new_config)
    }
}

/// 错误日志优先展示容器或主机内的绝对路径，便于排查绑定挂载。
fn diagnostic_path(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| {
        std::env::current_dir()
            .map(|current_dir| current_dir.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    })
}

/// 单次扫描提示词模板，插入值不会被再次当作占位符解析。
pub fn render_prompt_template(template: &str, values: &[(&str, &str)]) -> String {
    let mut rendered = String::with_capacity(template.len());
    let mut remaining = template;
    while let Some(start) = remaining.find("{{") {
        rendered.push_str(&remaining[..start]);
        let after_start = &remaining[start + 2..];
        let Some(end) = after_start.find("}}") else {
            rendered.push_str(&remaining[start..]);
            return rendered;
        };
        let name = &after_start[..end];
        if let Some((_, value)) = values.iter().find(|(key, _)| *key == name) {
            rendered.push_str(value);
        } else {
            rendered.push_str(&remaining[start..start + 2 + end + 2]);
        }
        remaining = &after_start[end + 2..];
    }
    rendered.push_str(remaining);
    rendered
}
