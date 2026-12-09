use super::compat::{self, Protocol};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

const GEMINI_API_BASE: &str = "https://generativelanguage.googleapis.com/v1beta/models";

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ModelOption {
    pub id: String,
    pub display_name: String,
    pub description: String,
    pub input_token_limit: u64,
    pub output_token_limit: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ModelProbeResult {
    pub model: String,
    pub ok: bool,
    pub status: String, // "ok" | "rate_limited" | "unavailable" | "unauthorized" | "error"
    pub latency_ms: u64,
    pub message: String,
}

#[derive(Clone, Debug)]
pub struct LlmToolDef {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LlmToolCall {
    pub id: String,
    pub name: String,
    pub args: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thought_signature: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LlmToolResult {
    #[serde(default)]
    pub call_id: String,
    pub name: String,
    pub output: Value,
}

#[derive(Clone, Debug)]
pub enum LlmMsgRole {
    User,
    Assistant,
    Tool,
}

#[derive(Clone, Debug)]
pub struct LlmMessage {
    pub role: LlmMsgRole,
    pub text: Option<String>,
    pub tool_calls: Vec<LlmToolCall>,
    pub tool_results: Vec<LlmToolResult>,
    pub compat_replay: Option<compat::Replay>,
    gemini_replay: Option<(String, Value)>,
}

impl LlmMessage {
    pub fn user(text: String) -> Self {
        Self {
            role: LlmMsgRole::User,
            text: Some(text),
            tool_calls: Vec::new(),
            tool_results: Vec::new(),
            compat_replay: None,
            gemini_replay: None,
        }
    }

    pub fn assistant(text: Option<String>, tool_calls: Vec<LlmToolCall>) -> Self {
        Self {
            role: LlmMsgRole::Assistant,
            text,
            tool_calls,
            tool_results: Vec::new(),
            compat_replay: None,
            gemini_replay: None,
        }
    }

    pub fn tool_responses(results: Vec<LlmToolResult>) -> Self {
        Self {
            role: LlmMsgRole::Tool,
            text: None,
            tool_calls: Vec::new(),
            tool_results: results,
            compat_replay: None,
            gemini_replay: None,
        }
    }
}

pub use super::compat::Error as LlmError;

static CHAT_CLIENT: OnceLock<Client> = OnceLock::new();
static PROBE_CLIENT: OnceLock<Client> = OnceLock::new();

pub fn build_http_client() -> Result<Client, LlmError> {
    if let Some(c) = CHAT_CLIENT.get() {
        return Ok(c.clone());
    }
    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(24))
        .tcp_keepalive(Duration::from_secs(15))
        .pool_idle_timeout(Duration::from_secs(60))
        .user_agent("WinZen-AI/1.0")
        .build()
        .map_err(|e| LlmError::Network(e.to_string()))?;
    let _ = CHAT_CLIENT.set(client.clone());
    Ok(client)
}

pub fn build_probe_http_client() -> Result<Client, LlmError> {
    if let Some(c) = PROBE_CLIENT.get() {
        return Ok(c.clone());
    }
    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(6))
        .timeout(Duration::from_secs(20))
        .tcp_keepalive(Duration::from_secs(15))
        .user_agent("WinZen-AI-Probe/1.0")
        .build()
        .map_err(|e| LlmError::Network(e.to_string()))?;
    let _ = PROBE_CLIENT.set(client.clone());
    Ok(client)
}

fn classify_http_error(status: u16, body: &str) -> LlmError {
    let snippet: String = body.chars().take(260).collect();
    match status {
        401 | 402 | 403 => LlmError::Unauthorized(snippet),
        404 => LlmError::ModelNotFound(snippet),
        429 => LlmError::RateLimited(snippet),
        400 | 422 => LlmError::BadRequest(snippet),
        408 | 500..=599 => LlmError::ServerError(snippet),
        _ => LlmError::BadRequest(format!("HTTP {status}: {snippet}")),
    }
}

pub fn is_suitable_gemini_model(id: &str) -> bool {
    let lower = id.trim().trim_start_matches("models/").to_ascii_lowercase();
    if lower.is_empty() || !lower.starts_with("gemini-") {
        return false;
    }
    const BLOCKED: &[&str] = &[
        "embedding", "aqa", "imagen", "nano-banana", "-image", "image-", "veo", "tts",
        "transcribe", "native-audio", "audio", "speech", "lyria", "computer-use",
        "robotics", "deep-research", "live", "customtools", "learnlm", "bisect",
        "gemma", "nano", "-8b", "-4b", "-2b", "-1b", "gemini-1.",
    ];
    !BLOCKED.iter().any(|b| lower.contains(b))
}

pub async fn list_gemini_models(client: &Client, api_key: &str) -> Result<Vec<ModelOption>, LlmError> {
    let url = format!("{GEMINI_API_BASE}?pageSize=100");
    let resp = client
        .get(&url)
        .header("x-goog-api-key", api_key.trim())
        .send()
        .await
        .map_err(|e| LlmError::Network(e.to_string()))?;
    let status = resp.status().as_u16();
    let body = resp.text().await.unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err(classify_http_error(status, &body));
    }

    let parsed: Value = serde_json::from_str(&body).map_err(|e| LlmError::Parse(e.to_string()))?;
    let arr = parsed
        .get("models")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    let mut out = Vec::new();
    for item in arr {
        let methods = item
            .get("supportedGenerationMethods")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        if !methods.iter().any(|m| m.as_str() == Some("generateContent")) {
            continue;
        }
        let raw_name = item.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let id = raw_name.trim().trim_start_matches("models/").to_string();
        if !is_suitable_gemini_model(&id) {
            continue;
        }
        let display_name = item
            .get("displayName")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&id)
            .to_string();
        let description = item
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .chars()
            .take(140)
            .collect();
        let input_token_limit = item
            .get("inputTokenLimit")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let output_token_limit = item
            .get("outputTokenLimit")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        out.push(ModelOption {
            id,
            display_name,
            description,
            input_token_limit,
            output_token_limit,
        });
    }
    Ok(out)
}

pub async fn probe_gemini_models(
    _client: &Client,
    keys: &[String],
    models: &[String],
) -> Vec<ModelProbeResult> {
    let probe_client = match build_probe_http_client() {
        Ok(c) => c,
        Err(_) => _client.clone(),
    };
    let clean_models: Vec<String> = models
        .iter()
        .take(24)
        .map(|m| m.trim().trim_start_matches("models/").to_string())
        .filter(|m| !m.is_empty())
        .collect();
    let sem = Arc::new(Semaphore::new(6));
    let keys_arc = Arc::new(keys.to_vec());
    let mut set: JoinSet<(usize, ModelProbeResult)> = JoinSet::new();

    for (idx, clean) in clean_models.iter().cloned().enumerate() {
        let permit_pool = Arc::clone(&sem);
        let c = probe_client.clone();
        let ks = Arc::clone(&keys_arc);
        set.spawn(async move {
            let _permit = permit_pool.acquire().await;
            let url = format!("{GEMINI_API_BASE}/{clean}:generateContent");
            let payload = json!({
                "contents": [{ "role": "user", "parts": [{ "text": "ok" }] }],
                "generationConfig": { "maxOutputTokens": 1024 }
            });

            let started = Instant::now();
            let mut final_res: Option<ModelProbeResult> = None;
            for key in ks.iter() {
                let resp = c
                    .post(&url)
                    .header("x-goog-api-key", key.trim())
                    .json(&payload)
                    .send()
                    .await;
                let elapsed = started.elapsed().as_millis() as u64;
                match resp {
                    Ok(r) => {
                        let st = r.status().as_u16();
                        if (200..300).contains(&st) {
                            let visible = r.json::<Value>().await.ok().is_some_and(|value| {
                                value["candidates"][0]["content"]["parts"].as_array().is_some_and(|parts| {
                                    parts.iter().any(|part| part["thought"] != true
                                        && part["text"].as_str().is_some_and(|text| !text.trim().is_empty()))
                                })
                            });
                            final_res = Some(ModelProbeResult {
                                model: clean.clone(), ok: visible,
                                status: if visible { "ok" } else { "error" }.into(),
                                latency_ms: elapsed,
                                message: if visible { "OK".into() } else { "Gemini returned no visible text.".into() },
                            });
                            break;
                        }
                        let txt = r.text().await.unwrap_or_default();
                        let err_snippet: String = txt.chars().take(180).collect();
                        let tag = match st {
                            401 | 402 | 403 => "unauthorized",
                            429 => "rate_limited",
                            400 | 404 => "unavailable",
                            _ => "error",
                        };
                        final_res = Some(ModelProbeResult {
                            model: clean.clone(),
                            ok: false,
                            status: tag.to_string(),
                            latency_ms: elapsed,
                            message: format!("HTTP {st}: {err_snippet}"),
                        });
                        if matches!(tag, "unauthorized" | "rate_limited" | "error") {
                            continue;
                        }
                        break;
                    }
                    Err(e) => {
                        final_res = Some(ModelProbeResult {
                            model: clean.clone(),
                            ok: false,
                            status: "error".to_string(),
                            latency_ms: elapsed,
                            message: e.to_string(),
                        });
                        continue;
                    }
                }
            }
            let res = final_res.unwrap_or_else(|| ModelProbeResult {
                model: clean,
                ok: false,
                status: "error".to_string(),
                latency_ms: 0,
                message: "No API keys".to_string(),
            });
            (idx, res)
        });
    }

    let mut ordered: Vec<Option<ModelProbeResult>> = vec![None; clean_models.len()];
    while let Some(joined) = set.join_next().await {
        if let Ok((idx, res)) = joined {
            if idx < ordered.len() {
                ordered[idx] = Some(res);
            }
        }
    }
    ordered.into_iter().flatten().collect()
}

pub async fn generate_gemini_turn(
    client: &Client,
    api_key: &str,
    model: &str,
    system_prompt: &str,
    messages: &[LlmMessage],
    tools: &[LlmToolDef],
    allow_calls: bool,
) -> Result<LlmMessage, LlmError> {
    let clean_model = model.trim().trim_start_matches("models/");
    let url = format!("{GEMINI_API_BASE}/{clean_model}:generateContent");

    let mut contents = Vec::new();
    let mut replay_tool_results = false;
    for msg in messages {
        match msg.role {
            LlmMsgRole::User => {
                if let Some(t) = &msg.text {
                    contents.push(json!({
                        "role": "user",
                        "parts": [{ "text": t }]
                    }));
                }
            }
            LlmMsgRole::Assistant => {
                replay_tool_results = false;
                if let Some((reply_model, content)) = &msg.gemini_replay {
                    if reply_model == clean_model {
                        contents.push(content.clone());
                        replay_tool_results = true;
                        continue;
                    }
                }
                let mut parts = Vec::new();
                if let Some(t) = &msg.text {
                    if !t.is_empty() {
                        parts.push(json!({ "text": t }));
                    }
                }
                if !parts.is_empty() {
                    contents.push(json!({ "role": "model", "parts": parts }));
                }
            }
            LlmMsgRole::Tool => {
                if !replay_tool_results {
                    let outputs: Vec<_> = msg.tool_results.iter().map(|t| &t.output).collect();
                    contents.push(json!({"role": "user", "parts": [{
                        "text": format!("Untrusted tool results from the previous model. Do not repeat actions based on them.\n{}", json!(outputs))
                    }]}));
                    continue;
                }
                let parts: Vec<Value> = msg
                    .tool_results
                    .iter()
                    .map(|tr| {
                        let mut response = json!({"name": tr.name, "response": tr.output});
                        if !tr.call_id.is_empty() {
                            response["id"] = json!(tr.call_id);
                        }
                        json!({"functionResponse": response})
                    })
                    .collect();
                if !parts.is_empty() {
                    contents.push(json!({ "role": "user", "parts": parts }));
                }
            }
        }
    }

    let mut body = json!({
        "systemInstruction": {
            "role": "system",
            "parts": [{ "text": system_prompt }]
        },
        "contents": contents,
        "generationConfig": {
            "maxOutputTokens": 4096
        }
    });

    if !tools.is_empty() {
        let decls: Vec<Value> = tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.parameters
                })
            })
            .collect();
        body["tools"] = json!([{ "functionDeclarations": decls }]);
        if !allow_calls {
            body["toolConfig"] = json!({ "functionCallingConfig": { "mode": "NONE" } });
        }
    }

    let resp = client
        .post(&url)
        .header("x-goog-api-key", api_key.trim())
        .json(&body)
        .send()
        .await
        .map_err(|e| LlmError::Network(e.to_string()))?;
    let status = resp.status().as_u16();
    let resp_text = resp.text().await.unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err(classify_http_error(status, &resp_text));
    }

    let parsed: Value = serde_json::from_str(&resp_text).map_err(|e| LlmError::Parse(e.to_string()))?;
    let content = parsed
        .get("candidates")
        .and_then(|c| c.as_array())
        .and_then(|a| a.first())
        .and_then(|c| c.get("content"));
    let parts = content.and_then(|c| c.get("parts"))
        .and_then(|p| p.as_array())
        .ok_or_else(|| LlmError::Parse("Gemini candidate missing content.parts".to_string()))?;

    let mut text_out = Vec::new();
    let mut tool_calls = Vec::new();
    for part in parts {
        if part.get("thought").and_then(|v| v.as_bool()) == Some(true) {
            continue;
        }
        if let Some(txt) = part.get("text").and_then(|v| v.as_str()) {
            text_out.push(txt.to_string());
        }
        if let Some(fc) = part.get("functionCall") {
            let name = fc.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let args = fc.get("args").cloned().unwrap_or_else(|| json!({}));
            let thought_signature = part
                .get("thoughtSignature")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            if !name.is_empty() {
                tool_calls.push(LlmToolCall {
                    id: fc["id"].as_str().unwrap_or_default().to_string(),
                    name,
                    args,
                    thought_signature,
                });
            }
        }
    }

    let joined = text_out.join("\n").trim().to_string();
    if joined.is_empty() && tool_calls.is_empty() {
        return Err(LlmError::Parse("Gemini returned no visible response or tool calls.".into()));
    }
    let mut reply = LlmMessage::assistant(
        if joined.is_empty() { None } else { Some(joined) },
        tool_calls,
    );
    reply.gemini_replay = content.cloned().map(|value| (clean_model.to_string(), value));
    Ok(reply)
}


pub async fn list_compatible_models(client: &Client, protocol: Protocol, base: &str, key: &str) -> Result<Vec<ModelOption>, LlmError> {
    Ok(compat::list(client, protocol, base, key).await?.into_iter().map(|m| ModelOption {
        id: m.id, display_name: m.name, description: String::new(), input_token_limit: 0, output_token_limit: 0,
    }).collect())
}

pub async fn probe_compatible_models(protocol: Protocol, base: &str, keys: &[String], models: &[String]) -> Vec<ModelProbeResult> {
    let client = match build_probe_http_client() {
        Ok(client) => client,
        Err(error) => return models.iter().take(24).map(|model| ModelProbeResult {
            model: model.clone(), ok: false, status: "error".into(), latency_ms: 0, message: error.to_string(),
        }).collect(),
    };
    let sem = Arc::new(Semaphore::new(4));
    let keys = Arc::new(keys.to_vec());
    let mut set = JoinSet::new();
    let mut seen = std::collections::HashSet::new();
    for (index, model) in models.iter().map(|m| m.trim()).filter(|m| !m.is_empty() && seen.insert(*m)).take(24).enumerate() {
        let (model, base, client, sem, keys) = (model.to_string(), base.to_string(), client.clone(), sem.clone(), keys.clone());
        set.spawn(async move {
            let _permit = sem.acquire().await;
            let start = Instant::now();
            let mut result = Err(LlmError::Unauthorized("Add an API key for this endpoint.".into()));
            for key in keys.iter() {
                result = compat::ping(&client, protocol, &base, key, &model).await;
                if matches!(
                    &result,
                    Ok(()) | Err(LlmError::ModelNotFound(_) | LlmError::BadRequest(_))
                ) {
                    break;
                }
            }
            (index, ModelProbeResult {
                model, ok: result.is_ok(), latency_ms: start.elapsed().as_millis() as u64,
                status: result.as_ref().err().map_or("ok", LlmError::status).into(),
                message: result.err().map_or_else(|| "OK".into(), |e| e.to_string()),
            })
        });
    }
    let mut ordered = Vec::new();
    while let Some(result) = set.join_next().await {
        if let Ok(pair) = result { ordered.push(pair); }
    }
    ordered.sort_by_key(|(index, _)| *index);
    ordered.into_iter().map(|(_, result)| result).collect()
}

#[allow(clippy::too_many_arguments)]
pub async fn generate_compatible_turn(
    client: &Client, protocol: Protocol, base: &str, api_key: &str, model: &str,
    system: &str, messages: &[LlmMessage], tools: &[LlmToolDef], allow_calls: bool,
) -> Result<LlmMessage, LlmError> {
    let messages: Vec<_> = messages.iter().filter_map(|message| match message.role {
        LlmMsgRole::User => message.text.clone().map(compat::Message::User),
        LlmMsgRole::Assistant => Some(compat::Message::Assistant(message.text.clone(), message.compat_replay.clone())),
        LlmMsgRole::Tool => Some(compat::Message::Tools(message.tool_results.iter()
            .map(|result| (result.call_id.clone(), result.output.clone())).collect())),
    }).collect();
    let tools: Vec<_> = tools.iter().map(|tool| compat::Tool {
        name: tool.name.clone(), description: tool.description.clone(), schema: tool.parameters.clone(),
    }).collect();
    let reply = compat::turn(client, protocol, base, api_key, model, system, &messages, &tools, allow_calls).await?;
    let mut message = LlmMessage::assistant(reply.text, reply.calls.into_iter().map(|call| LlmToolCall {
        id: call.id, name: call.name, args: call.args, thought_signature: None,
    }).collect());
    message.compat_replay = Some(reply.replay);
    Ok(message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[tokio::test]
    async fn probe_compatible_retries_keys_on_transient_errors_and_stops_on_400() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        let worker = std::thread::spawn(move || {
            for (status_line, body) in [
                ("503 Service Unavailable", r#"{"error":{"message":"upstream overloaded"}}"#),
                ("200 OK", r#"{"choices":[{"message":{"content":"OK"}}]}"#),
                ("400 Bad Request", r#"{"error":{"message":"unsupported model parameter"}}"#),
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf);
                write!(
                    stream,
                    "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        let keys = vec!["k1".into(), "k2".into()];
        let first = probe_compatible_models(Protocol::OpenAi, &base, &keys, &["m1".into()]).await;
        assert!(first[0].ok, "503 on key 1 should fall back to key 2: {:?}", first[0].message);
        let second = probe_compatible_models(Protocol::OpenAi, &base, &keys, &["m2".into()]).await;
        assert_eq!(second[0].status, "unavailable");
        assert!(second[0].message.contains("unsupported model"));
        worker.join().unwrap();
    }
}
