use crate::db::{presets, Provider};
use reqwest::{redirect::Policy, Url};
use serde_json::Value;
use std::collections::BTreeSet;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct EndpointProbeResult {
    pub latency_ms: i64,
    pub models: Option<Vec<String>>,
}

pub fn validate_base_url(value: &str) -> Result<Url, String> {
    let url = Url::parse(value.trim()).map_err(|_| "请输入有效的接口地址".to_string())?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err("接口地址必须以 http:// 或 https:// 开头".into());
    }
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("地址不能包含账号、密码、查询参数或锚点".into());
    }
    if value.contains("YOUR_ACCOUNT_ID") {
        return Err("请填写接口地址中的账号 ID".into());
    }
    let path = url.path().trim_end_matches('/');
    if ["/chat/completions", "/messages", "/models"]
        .iter()
        .any(|suffix| path.ends_with(suffix))
    {
        return Err("请填写基础接口地址，不要包含聊天或模型列表请求路径".into());
    }
    Ok(url)
}

fn validate_protocol(protocol: &str) -> Result<(), String> {
    if !["openai", "anthropic", "gemini", "openrouter", "ollama", "chatgpt", "grok"]
        .contains(&protocol)
    {
        return Err("不支持的服务商协议".into());
    }
    Ok(())
}

pub fn validate_provider(provider: &mut Provider) -> Result<(), String> {
    provider.name = provider.name.trim().to_string();
    if provider.id.trim().is_empty() || provider.name.is_empty() {
        return Err("请输入服务商名称".into());
    }
    validate_protocol(&provider.protocol)?;
    validate_base_url(&provider.base_url)?;
    provider.base_url = provider.base_url.trim().trim_end_matches('/').to_string();
    if let Some(id) = provider.preset_id.clone() {
        match presets::get_default_presets()
            .into_iter()
            .find(|p| p.id == id)
        {
            Some(preset) => {
                if provider.protocol != preset.protocol {
                    return Err("预设的协议不能修改，请改为自定义配置".into());
                }
            }
            None => {
                // 历史已移除预设自动平滑降级为自定义配置，确保老用户编辑保存不被阻断
                provider.preset_id = None;
            }
        }
    }
    let mut seen = BTreeSet::new();
    provider.api_keys = provider
        .api_keys
        .iter()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty() && seen.insert(v.clone()))
        .collect();
    if provider
        .api_keys
        .iter()
        .any(|key| key.chars().any(char::is_control))
    {
        return Err("API 密钥不能包含换行或控制字符".into());
    }
    seen.clear();
    provider.models = provider
        .models
        .iter()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty() && seen.insert(v.clone()))
        .collect();
    if provider.models.is_empty() {
        return Err("请至少选择一个模型".into());
    }
    if provider.models.iter().any(|m| {
        m.chars()
            .any(|c| c.is_whitespace() || c == ',' || c == '，')
    }) {
        return Err("模型 ID 不能包含空格或逗号，请分别添加模型".into());
    }
    provider.default_model = None;
    Ok(())
}

pub(crate) fn models_url(protocol: &str, base: &str) -> Result<Url, String> {
    validate_protocol(protocol)?;
    let mut url = validate_base_url(base)?;
    let path = url.path().trim_end_matches('/');
    // Use the same API base as the gateway's chat requests, including custom version paths.
    let path = if (protocol == "anthropic" || protocol == "openai")
        && (path.is_empty() || path == "/api")
    {
        if path == "/api" {
            "/api/v1/models".to_string()
        } else {
            "/v1/models".to_string()
        }
    } else {
        format!("{path}/models")
    };
    url.set_path(&path);
    Ok(url)
}

fn clean_model_id(raw_id: &str) -> String {
    let trimmed = raw_id.trim();
    // 检查是否为第三方代理针对 Claude 客户端混淆编码的模型名：claude-fable-*-dd-<reversed_name>
    if let Some(rest) = trimmed.strip_prefix("claude-fable-") {
        if let Some(pos) = rest.find("-dd-") {
            let encoded = &rest[pos + 4..];
            if !encoded.is_empty() {
                let decoded: String = encoded.chars().rev().collect();
                return decoded;
            }
        }
    }
    trimmed.to_string()
}

fn extract_upstream_display_name(protocol: &str, item: &Value) -> Option<String> {
    let raw = if protocol == "gemini" {
        item.get("displayName")
            .or_else(|| item.get("display_name"))
            .and_then(|v| v.as_str())
    } else {
        item.get("displayName")
            .or_else(|| item.get("display_name"))
            .or_else(|| item.get("name"))
            .and_then(|v| v.as_str())
    };
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn parse_page(protocol: &str, body: &Value) -> Result<(Vec<String>, Option<String>), String> {
    let items = body[if protocol == "gemini" {
        "models"
    } else {
        "data"
    }]
    .as_array()
    .ok_or("服务商未返回兼容的模型列表")?;
    let mut models = Vec::new();
    let mut discovered_names: Vec<(String, String)> = Vec::new();
    for item in items {
        if protocol == "gemini"
            && !item["supportedGenerationMethods"]
                .as_array()
                .is_some_and(|methods| {
                    methods
                        .iter()
                        .any(|m| m.as_str() == Some("generateContent"))
                })
        {
            continue;
        }
        let id = item[if protocol == "gemini" { "name" } else { "id" }]
            .as_str()
            .ok_or("模型列表中缺少模型 ID")?;
        let id = if protocol == "gemini" {
            id.strip_prefix("models/").unwrap_or(id)
        } else {
            id
        };
        let cleaned = clean_model_id(id);
        if !cleaned.trim().is_empty() {
            if let Some(n) = extract_upstream_display_name(protocol, item) {
                discovered_names.push((cleaned.clone(), n));
            }
            models.push(cleaned);
        }
    }
    if !discovered_names.is_empty() {
        crate::model_catalog::register_dynamic_models(&discovered_names);
    }
    let next = if protocol == "gemini" {
        body["nextPageToken"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    } else if body["has_more"].as_bool() == Some(true) {
        Some(
            body["last_id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or("模型列表分页信息不完整")?
                .to_string(),
        )
    } else {
        None
    };
    Ok((models, next))
}

pub fn is_non_chat_model_id(id: &str) -> bool {
    let lower = id.trim().to_ascii_lowercase();
    let tail = lower.rsplit('/').next().unwrap_or(&lower);
    const KEYWORDS: &[&str] = &[
        "embedding",
        "-embed",
        "_embed",
        "bge-",
        "whisper",
        "tts",
        "moderation",
        "transcribe",
        "rerank",
        "babbage",
        "davinci",
        "audio-preview",
        "realtime-preview",
        "gpt-live",
        "imagine-video",
        "sora",
        "veo",
        "dall-e",
    ];
    KEYWORDS
        .iter()
        .any(|kw| lower.contains(kw) || tail.contains(kw))
}

fn filter_chat_models(raw: Vec<String>) -> Vec<String> {
    let filtered: Vec<String> = raw
        .iter()
        .filter(|id| !is_non_chat_model_id(id))
        .cloned()
        .collect();
    if filtered.is_empty() {
        raw
    } else {
        filtered
    }
}

pub(crate) fn apply_models_request_headers(
    mut request: reqwest::RequestBuilder,
    protocol: &str,
    api_key: &str,
) -> reqwest::RequestBuilder {
    let key = api_key.trim();
    if protocol == "anthropic" {
        request = request
            .header("anthropic-version", "2023-06-01")
            .query(&[("limit", "1000")]);
        if !key.is_empty() {
            request = request.header("x-api-key", key).bearer_auth(key);
        }
    } else if protocol == "gemini" {
        request = request.query(&[("pageSize", "1000")]);
        if !key.is_empty() {
            request = request.header("x-goog-api-key", key);
        }
    } else if !key.is_empty() {
        request = request.bearer_auth(key);
    }
    request
}

async fn fetch_models_internal(
    protocol: &str,
    base_url: &str,
    api_key: &str,
    per_request_timeout: Duration,
    total_timeout: Duration,
    allow_non_model_2xx: bool,
) -> Result<EndpointProbeResult, String> {
    let url = models_url(protocol, base_url)?;
    // Never forward a draft credential to a redirected host. Avoid echoing request URLs or bodies in errors.
    let default_ua = format!("Pivot/{} ({})", env!("CARGO_PKG_VERSION"), std::env::consts::OS);
    let client = reqwest::Client::builder()
        .user_agent(default_ua)
        .redirect(Policy::none())
        .timeout(per_request_timeout)
        .build()
        .map_err(|_| "无法创建模型请求")?;

    tokio::time::timeout(total_timeout, async {
        let mut models = BTreeSet::new();
        let mut cursor: Option<String> = None;
        let mut visited = BTreeSet::new();
        let mut first_latency_ms: Option<i64> = None;

        for page_idx in 0..100 {
            let mut request = apply_models_request_headers(client.get(url.clone()), protocol, api_key);
            if let Some(next) = &cursor {
                request = request.query(&[(
                    if protocol == "gemini" {
                        "pageToken"
                    } else {
                        "after_id"
                    },
                    next,
                )]);
            }

            let req_start = Instant::now();
            let mut response = request.send().await.map_err(|e| {
                if e.is_timeout() {
                    "获取模型超时，请重试"
                } else {
                    "无法连接服务商，请检查地址、网络和密钥格式"
                }
            })?;
            if first_latency_ms.is_none() {
                first_latency_ms = Some((req_start.elapsed().as_millis() as i64).max(1));
            }

            match response.status().as_u16() {
                200..=299 => {}
                401 | 403 => return Err("认证失败或没有模型列表权限，请检查 API 密钥".into()),
                404 | 405 | 501 => {
                    return Err("此地址不支持模型获取，请检查基础地址或手动添加模型".into())
                }
                429 => return Err("服务商请求频率受限，请稍后重试".into()),
                300..=399 => return Err("接口返回重定向，请直接填写最终服务地址后重试".into()),
                code => return Err(format!("服务商获取模型失败（HTTP {code}）")),
            }

            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|_| "读取模型列表失败")?
            {
                if bytes.len() + chunk.len() > 4 * 1024 * 1024 {
                    return Err("模型列表响应过大".into());
                }
                bytes.extend_from_slice(&chunk);
            }

            let body: Value = match serde_json::from_slice(&bytes) {
                Ok(v) => v,
                Err(_) if allow_non_model_2xx && page_idx == 0 => {
                    return Ok(EndpointProbeResult {
                        latency_ms: first_latency_ms.unwrap_or(1),
                        models: None,
                    });
                }
                Err(_) => return Err("服务商返回了无法识别的模型列表".into()),
            };

            let (page, next) = match parse_page(protocol, &body) {
                Ok(parsed) => parsed,
                Err(_) if allow_non_model_2xx && page_idx == 0 => {
                    return Ok(EndpointProbeResult {
                        latency_ms: first_latency_ms.unwrap_or(1),
                        models: None,
                    });
                }
                Err(err) => return Err(err),
            };

            models.extend(page);
            match next {
                None => {
                    let filtered = filter_chat_models(models.into_iter().collect());
                    return Ok(EndpointProbeResult {
                        latency_ms: first_latency_ms.unwrap_or(1),
                        models: Some(filtered),
                    });
                }
                Some(next) if visited.insert(next.clone()) => cursor = Some(next),
                Some(_) => return Err("服务商返回了重复的分页信息，请稍后重试".into()),
            }
        }
        Err("模型列表分页过多，请缩小服务商返回范围或手动添加".into())
    })
    .await
    .map_err(|_| "获取模型超时，请重试".to_string())?
}

pub async fn fetch_models(
    protocol: &str,
    base_url: &str,
    api_key: &str,
) -> Result<Vec<String>, String> {
    let res = fetch_models_internal(
        protocol,
        base_url,
        api_key,
        Duration::from_secs(15),
        Duration::from_secs(30),
        false,
    )
    .await?;
    res.models.ok_or_else(|| "服务商未返回兼容的模型列表".to_string())
}

pub async fn probe_endpoint(
    protocol: &str,
    base_url: &str,
    api_key: &str,
) -> Result<EndpointProbeResult, String> {
    fetch_models_internal(
        protocol,
        base_url,
        api_key,
        Duration::from_secs(10),
        Duration::from_secs(20),
        true,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        extract::Query,
        http::{HeaderMap, StatusCode},
        response::Redirect,
        routing::get,
        Json, Router,
    };
    use serde_json::json;
    use std::collections::HashMap;

    #[tokio::test]
    async fn discovery_handles_auth_pagination_errors_and_redirects() {
        async fn anthropic(
            headers: HeaderMap,
            Query(query): Query<HashMap<String, String>>,
        ) -> Json<Value> {
            assert_eq!(headers["x-api-key"], "test-key");
            assert_eq!(headers["anthropic-version"], "2023-06-01");
            assert_eq!(headers["authorization"], "Bearer test-key");
            if query.contains_key("after_id") {
                Json(json!({"data":[{"id":"claude-b"},{"id":"claude-a"}],"has_more":false}))
            } else {
                Json(json!({"data":[{"id":"claude-a"}],"has_more":true,"last_id":"claude-a"}))
            }
        }
        async fn gemini(
            headers: HeaderMap,
            Query(query): Query<HashMap<String, String>>,
        ) -> Json<Value> {
            assert_eq!(headers["x-goog-api-key"], "test-key");
            assert!(!query.contains_key("key"));
            if query.contains_key("pageToken") {
                Json(
                    json!({"models":[{"name":"models/gemini-b","supportedGenerationMethods":["generateContent"]}]}),
                )
            } else {
                Json(
                    json!({"models":[{"name":"models/gemini-a","supportedGenerationMethods":["generateContent"]},{"name":"models/embedding","supportedGenerationMethods":["embedContent"]}],"nextPageToken":"next"}),
                )
            }
        }
        let app = Router::new()
            .route("/v1/models", get(anthropic))
            .route("/v1beta/models", get(gemini))
            .route(
                "/compat/models",
                get(|headers: HeaderMap| async move {
                    assert_eq!(headers["authorization"], "Bearer test-key");
                    Json(json!({"data":[{"id":"model-a"}]}))
                }),
            )
            .route(
                "/denied/models",
                get(|| async { (StatusCode::UNAUTHORIZED, "secret-upstream-body") }),
            )
            .route(
                "/redirect/models",
                get(|| async { Redirect::temporary("/compat/models") }),
            )
            .route(
                "/broken/models",
                get(|| async { Json(json!({"wrong": []})) }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        assert_eq!(
            fetch_models("anthropic", &format!("{base}/v1"), "test-key")
                .await
                .unwrap(),
            ["claude-a", "claude-b"]
        );
        assert_eq!(
            fetch_models("gemini", &format!("{base}/v1beta"), "test-key")
                .await
                .unwrap(),
            ["gemini-a", "gemini-b"]
        );
        for protocol in ["openai", "openrouter", "ollama"] {
            assert_eq!(
                fetch_models(protocol, &format!("{base}/compat"), "test-key")
                    .await
                    .unwrap(),
                ["model-a"]
            );
        }
        let error = fetch_models("openai", &format!("{base}/denied"), "test-key")
            .await
            .unwrap_err();
        assert!(error.contains("认证失败") && !error.contains("secret"));
        assert!(
            fetch_models("openai", &format!("{base}/redirect"), "test-key")
                .await
                .unwrap_err()
                .contains("重定向")
        );
        assert!(fetch_models("openai", &format!("{base}/broken"), "")
            .await
            .is_err());
        server.abort();
    }

    #[test]
    fn preset_protocol_is_locked_url_editable_and_deleted_preset_falls_back() {
        let mut provider: Provider = serde_json::from_value(json!({
            "id":"prov-test", "presetId":"openai", "name":"Test", "protocol":"openai",
            "baseUrl":"https://api.openai.com/v1", "apiKeys":[" test ","test"], "models":["org/model:tag"],
            "enabled":false, "priority":72, "weight":3, "timeoutSecs":180
        })).unwrap();
        validate_provider(&mut provider).unwrap();
        assert_eq!(provider.api_keys, ["test"]);
        assert!(!provider.enabled);
        assert_eq!(provider.timeout_secs, 180);

        // 允许预设覆盖 base_url（如国内分站 / Coding Plan / 反代）
        provider.base_url = "https://other.example/v1".into();
        validate_provider(&mut provider).unwrap();
        assert_eq!(provider.preset_id.as_deref(), Some("openai"));

        // 预设仍锁定 protocol
        provider.protocol = "anthropic".into();
        assert!(validate_provider(&mut provider)
            .unwrap_err()
            .contains("自定义"));
        provider.preset_id = None;
        validate_provider(&mut provider).unwrap();

        // 历史已移除的预设 ID 自动平滑降级为自定义配置，不阻塞保存
        provider.preset_id = Some("lingyiwanwu".into());
        validate_provider(&mut provider).unwrap();
        assert_eq!(provider.preset_id, None);

        provider.models = vec!["one,two".into()];
        assert!(validate_provider(&mut provider).is_err());

        let mut chatgpt_prov: Provider = serde_json::from_value(json!({
            "id":"prov-chatgpt", "presetId":"chatgpt_subscription", "name":"ChatGPT", "protocol":"chatgpt",
            "baseUrl":"https://chatgpt.com/backend-api", "apiKeys":[], "models":["gpt-5"],
            "enabled":true, "priority":10, "weight":1, "timeoutSecs":60
        })).unwrap();
        validate_provider(&mut chatgpt_prov).unwrap();

        let mut grok_prov: Provider = serde_json::from_value(json!({
            "id":"prov-grok", "presetId":"grok_subscription", "name":"Grok", "protocol":"grok",
            "baseUrl":"https://cli-chat-proxy.grok.com/v1", "apiKeys":[], "models":["grok-4.7"],
            "enabled":true, "priority":10, "weight":1, "timeoutSecs":60
        })).unwrap();
        validate_provider(&mut grok_prov).unwrap();
    }

    #[test]
    fn non_chat_model_filtering_keeps_chat_and_image_models() {
        let raw = vec![
            "claude-haiku-5-5".to_string(),
            "deepseek-v4-pro".to_string(),
            "gpt-image-2.5-sunburst".to_string(),
            "text-embedding-3-small".to_string(),
            "qwen3-embedding-8b".to_string(),
            "codestral-embed".to_string(),
            "whisper-1".to_string(),
            "gpt-transcribe".to_string(),
            "bge-m3".to_string(),
        ];
        assert_eq!(
            filter_chat_models(raw),
            vec!["claude-haiku-5-5", "deepseek-v4-pro", "gpt-image-2.5-sunburst"]
        );

        // 若全部模型命中过滤词（纯自定义场景），保留原列表不滤空
        let only_embed = vec!["text-embedding-3-small".to_string()];
        assert_eq!(filter_chat_models(only_embed.clone()), only_embed);
    }

    #[tokio::test]
    async fn probe_endpoint_checks_status_and_extracts_models() {
        let app = Router::new()
            .route(
                "/ok/v1/models",
                get(|| async { Json(json!({"data":[{"id":"gpt-5"},{"id":"text-embedding-3-small"}]})) }),
            )
            .route(
                "/non_models/v1/models",
                get(|| async { Json(json!({"status": "healthy"})) }),
            )
            .route(
                "/denied/v1/models",
                get(|| async { (StatusCode::UNAUTHORIZED, "bad key") }),
            )
            .route(
                "/missing/v1/models",
                get(|| async { (StatusCode::NOT_FOUND, "not found") }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let ok_res = probe_endpoint("openai", &format!("{base}/ok/v1"), "k")
            .await
            .unwrap();
        assert!(ok_res.latency_ms >= 1);
        assert_eq!(ok_res.models, Some(vec!["gpt-5".to_string()]));

        let non_model_res = probe_endpoint("openai", &format!("{base}/non_models/v1"), "k")
            .await
            .unwrap();
        assert!(non_model_res.latency_ms >= 1);
        assert_eq!(non_model_res.models, None);

        let denied = probe_endpoint("openai", &format!("{base}/denied/v1"), "k")
            .await
            .unwrap_err();
        assert!(denied.contains("认证失败"));

        let missing = probe_endpoint("openai", &format!("{base}/missing/v1"), "k")
            .await
            .unwrap_err();
        assert!(missing.contains("不支持"));

        server.abort();
    }

    #[test]
    fn rejects_invalid_addresses_and_preserves_model_ids() {
        for address in [
            "file:///tmp/key",
            "https://user:pass@example.com/v1",
            "https://example.com?key=secret",
            "https://example.com/v1/chat/completions",
        ] {
            assert!(validate_base_url(address).is_err());
        }
        assert_eq!(
            models_url("openai", "https://example.com/compatible/v1/")
                .unwrap()
                .as_str(),
            "https://example.com/compatible/v1/models"
        );
        assert_eq!(
            parse_page("openai", &json!({"data":[{"id":"org/model:tag"}]}))
                .unwrap()
                .0,
            ["org/model:tag"]
        );
        assert!(parse_page("anthropic", &json!({"data":[],"has_more":true})).is_err());
    }

    #[test]
    fn test_clean_model_id() {
        assert_eq!(
            clean_model_id("claude-fable-5-dd-hgih-hsalf-8.3-inimeg"),
            "gemini-3.8-flash-high"
        );
        assert_eq!(
            clean_model_id("claude-fable-5-dd-muidem-b021-sso-tpg"),
            "gpt-oss-120b-medium"
        );
        assert_eq!(
            clean_model_id("claude-sonnet-4-6"),
            "claude-sonnet-4-6"
        );
    }

    #[test]
    fn gemini_extracts_display_name_without_resource_name_pollution() {
        let item_without_display = json!({
            "name": "models/gemini-2.5-pro",
            "supportedGenerationMethods": ["generateContent"]
        });
        assert_eq!(
            extract_upstream_display_name("gemini", &item_without_display),
            None
        );

        let item_with_display = json!({
            "name": "models/gemini-test-dyn-a",
            "displayName": "Gemini Test Dynamic A",
            "supportedGenerationMethods": ["generateContent"]
        });
        assert_eq!(
            extract_upstream_display_name("gemini", &item_with_display).as_deref(),
            Some("Gemini Test Dynamic A")
        );

        let (parsed, _) = parse_page(
            "gemini",
            &json!({
                "models": [item_with_display, item_without_display]
            }),
        )
        .unwrap();
        assert_eq!(parsed, vec!["gemini-test-dyn-a", "gemini-2.5-pro"]);
        assert_eq!(
            crate::model_catalog::resolve_model_display_name("gemini-test-dyn-a", None),
            "Gemini Test Dynamic A"
        );
        // 没有 displayName 时不污染 models/gemini-2.5-pro
        assert_ne!(
            crate::model_catalog::resolve_model_display_name("gemini-2.5-pro", None),
            "models/gemini-2.5-pro"
        );
    }
}
