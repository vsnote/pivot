use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Preset {
    pub id: String,
    pub name: String,
    pub protocol: String,
    pub base_url: String,
    pub default_models: Vec<String>,
    pub description: String,
    pub category: String,
    pub icon: Option<String>,
    #[serde(default)]
    pub auth_type: Option<String>,
}

/// 无需 API Key 即可直接调用 /models 探测列表的预设（公开模型目录或本地部署）
pub fn preset_supports_keyless_model_fetch(preset_id: &str) -> bool {
    matches!(
        preset_id,
        "opencode" | "opencode_zen" | "openrouter" | "ollama" | "lmstudio"
    )
}

pub fn get_default_presets() -> Vec<Preset> {
    vec![
        Preset {
            id: "antigravity".to_string(),
            name: "Antigravity".to_string(),
            protocol: "gemini".to_string(),
            base_url: "https://daily-cloudcode-pa.googleapis.com".to_string(),
            default_models: vec![],
            description: "Antigravity 官方订阅账号池，免 API Key 聚合调用 Claude 与 Gemini 模型"
                .to_string(),
            category: "官方订阅".to_string(),
            icon: Some("antigravity".to_string()),
            auth_type: Some("subscription_pool".to_string()),
        },
        Preset {
            id: "chatgpt_subscription".to_string(),
            name: "ChatGPT".to_string(),
            protocol: "chatgpt".to_string(),
            base_url: "https://chatgpt.com/backend-api".to_string(),
            default_models: vec![],
            description: "OpenAI ChatGPT Plus / Pro 官方订阅账号池，直接消耗个人订阅配额，免 API Key 调用"
                .to_string(),
            category: "官方订阅".to_string(),
            icon: Some("openai".to_string()),
            auth_type: Some("subscription_pool".to_string()),
        },
        Preset {
            id: "grok_subscription".to_string(),
            name: "Grok".to_string(),
            protocol: "grok".to_string(),
            base_url: "https://cli-chat-proxy.grok.com/v1".to_string(),
            default_models: vec![],
            description: "xAI Grok / Grok Build 官方订阅账号池，免 API Key 调用 Grok 4.7、Composer 与生图模型"
                .to_string(),
            category: "官方订阅".to_string(),
            icon: Some("grok".to_string()),
            auth_type: Some("subscription_pool".to_string()),
        },
        Preset {
            id: "opencode".to_string(),
            name: "OpenCode Go".to_string(),
            protocol: "openai".to_string(),
            base_url: "https://opencode.ai/zen/go/v1".to_string(),
            default_models: vec![],
            description: "OpenCode Go 订阅接口，聚合 DeepSeek、GLM、Kimi、Qwen、MiniMax 等模型"
                .to_string(),
            category: "常用服务商".to_string(),
            icon: Some("opencode".to_string()),
            auth_type: None,
        },
        Preset {
            id: "opencode_zen".to_string(),
            name: "OpenCode Zen".to_string(),
            protocol: "openai".to_string(),
            base_url: "https://opencode.ai/zen/v1".to_string(),
            default_models: vec![],
            description: "OpenCode Zen 按量付费接口，提供全量编程与多模态模型目录"
                .to_string(),
            category: "常用服务商".to_string(),
            icon: Some("opencode".to_string()),
            auth_type: None,
        },
        Preset {
            id: "anthropic".to_string(),
            name: "Anthropic".to_string(),
            protocol: "anthropic".to_string(),
            base_url: "https://api.anthropic.com/v1".to_string(),
            default_models: vec![],
            description: "Anthropic 官方 API，原生支持 Claude 系列编程与推理模型"
                .to_string(),
            category: "常用服务商".to_string(),
            icon: Some("anthropic".to_string()),
            auth_type: None,
        },
        Preset {
            id: "openai".to_string(),
            name: "OpenAI".to_string(),
            protocol: "openai".to_string(),
            base_url: "https://api.openai.com/v1".to_string(),
            default_models: vec![],
            description: "OpenAI 官方 API，填入密钥后动态获取可用 GPT 与推理模型"
                .to_string(),
            category: "常用服务商".to_string(),
            icon: Some("openai".to_string()),
            auth_type: None,
        },
        Preset {
            id: "gemini".to_string(),
            name: "Google Gemini".to_string(),
            protocol: "gemini".to_string(),
            base_url: "https://generativelanguage.googleapis.com/v1beta".to_string(),
            default_models: vec![],
            description: "Google Gemini 官方 API，支持开发者 API Key 直连".to_string(),
            category: "常用服务商".to_string(),
            icon: Some("gemini".to_string()),
            auth_type: None,
        },
        Preset {
            id: "deepseek".to_string(),
            name: "DeepSeek".to_string(),
            protocol: "openai".to_string(),
            base_url: "https://api.deepseek.com".to_string(),
            default_models: vec![],
            description: "DeepSeek 官方 API，填入 API 密钥后从官方端点动态获取真实可用模型"
                .to_string(),
            category: "常用服务商".to_string(),
            icon: Some("deepseek".to_string()),
            auth_type: None,
        },
        Preset {
            id: "openrouter".to_string(),
            name: "OpenRouter".to_string(),
            protocol: "openai".to_string(),
            base_url: "https://openrouter.ai/api/v1".to_string(),
            default_models: vec![],
            description: "通用模型聚合平台，单个 Key 聚合多家主流与开源大模型"
                .to_string(),
            category: "常用服务商".to_string(),
            icon: Some("openrouter".to_string()),
            auth_type: None,
        },
        Preset {
            id: "xai".to_string(),
            name: "xAI".to_string(),
            protocol: "openai".to_string(),
            base_url: "https://api.x.ai/v1".to_string(),
            default_models: vec![],
            description: "xAI Grok 官方 API，填入密钥后获取可用模型".to_string(),
            category: "常用服务商".to_string(),
            icon: Some("xai".to_string()),
            auth_type: None,
        },
        Preset {
            id: "zhipu".to_string(),
            name: "智谱 AI".to_string(),
            protocol: "openai".to_string(),
            base_url: "https://open.bigmodel.cn/api/paas/v4".to_string(),
            default_models: vec![],
            description: "智谱开放平台 GLM 系列大模型，支持修改为 Coding Plan 专用端点"
                .to_string(),
            category: "常用服务商".to_string(),
            icon: Some("zhipu".to_string()),
            auth_type: None,
        },
        Preset {
            id: "moonshot".to_string(),
            name: "Moonshot AI".to_string(),
            protocol: "openai".to_string(),
            base_url: "https://api.moonshot.cn/v1".to_string(),
            default_models: vec![],
            description: "Moonshot Kimi 官方开放平台，擅长长文本与代码工程理解"
                .to_string(),
            category: "常用服务商".to_string(),
            icon: Some("moonshot".to_string()),
            auth_type: None,
        },
        Preset {
            id: "qwen".to_string(),
            name: "通义千问".to_string(),
            protocol: "openai".to_string(),
            base_url: "https://dashscope.aliyuncs.com/compatible-mode/v1".to_string(),
            default_models: vec![],
            description: "阿里云百炼大模型平台 OpenAI 兼容接口".to_string(),
            category: "常用服务商".to_string(),
            icon: Some("qwen".to_string()),
            auth_type: None,
        },
        Preset {
            id: "minimax".to_string(),
            name: "MiniMax".to_string(),
            protocol: "openai".to_string(),
            base_url: "https://api.minimaxi.com/v1".to_string(),
            default_models: vec![],
            description: "MiniMax 官方 OpenAI 兼容接口（国际版可改用 api.minimax.io/v1）"
                .to_string(),
            category: "常用服务商".to_string(),
            icon: Some("minimax".to_string()),
            auth_type: None,
        },
        Preset {
            id: "siliconflow".to_string(),
            name: "SiliconFlow".to_string(),
            protocol: "openai".to_string(),
            base_url: "https://api.siliconflow.cn/v1".to_string(),
            default_models: vec![],
            description: "硅基流动高并发大模型推理服务，支持主流开源模型"
                .to_string(),
            category: "常用服务商".to_string(),
            icon: Some("siliconflow".to_string()),
            auth_type: None,
        },
        Preset {
            id: "groq".to_string(),
            name: "Groq".to_string(),
            protocol: "openai".to_string(),
            base_url: "https://api.groq.com/openai/v1".to_string(),
            default_models: vec![],
            description: "基于 LPU 架构的极速推理云服务".to_string(),
            category: "常用服务商".to_string(),
            icon: Some("groq".to_string()),
            auth_type: None,
        },
        Preset {
            id: "mistral".to_string(),
            name: "Mistral AI".to_string(),
            protocol: "openai".to_string(),
            base_url: "https://api.mistral.ai/v1".to_string(),
            default_models: vec![],
            description: "Mistral 官方 API，提供 Codestral 与 Mistral 系列模型"
                .to_string(),
            category: "常用服务商".to_string(),
            icon: Some("mistral".to_string()),
            auth_type: None,
        },
        Preset {
            id: "ollama".to_string(),
            name: "Ollama".to_string(),
            protocol: "openai".to_string(),
            base_url: "http://localhost:11434/v1".to_string(),
            default_models: vec![],
            description: "本地纯离线运行开源模型，自动读取本地已拉取模型列表"
                .to_string(),
            category: "本地部署".to_string(),
            icon: Some("ollama".to_string()),
            auth_type: None,
        },
        Preset {
            id: "lmstudio".to_string(),
            name: "LM Studio".to_string(),
            protocol: "openai".to_string(),
            base_url: "http://localhost:1234/v1".to_string(),
            default_models: vec![],
            description: "通过 LM Studio 本地加载并运行各类量化 GGUF 模型"
                .to_string(),
            category: "本地部署".to_string(),
            icon: Some("lmstudio".to_string()),
            auth_type: None,
        },
    ]
}
