//! 帮助与留言：把用户在客户端内填写的反馈转发到 Cloudflare Worker，
//! 由 Worker 在服务端安全创建私有 GitHub Issue（用户无需 GitHub 账号）。

use crate::app::AppState;
use crate::edition;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::atomic::Ordering;
use std::time::Duration;

/// 默认留言中转地址。可通过编译期或运行期环境变量 CFY_FEEDBACK_URL 覆盖。
const DEFAULT_FEEDBACK_URL: &str = match option_env!("CFY_FEEDBACK_URL") {
    Some(v) => v,
    None => "https://cfy-feedback.yqi99854.workers.dev",
};

const MAX_MESSAGE_LEN: usize = 2000;
const MAX_CONTACT_LEN: usize = 120;
const MAX_ERROR_CTX_LEN: usize = 400;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct FeedbackMeta {
    app_name: String,
    edition: String,
    version: String,
    os: String,
    arch: String,
    language: String,
    connected: bool,
    tun_enabled: bool,
    global_mode: bool,
    sub_count: usize,
    node_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    error_context: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct FeedbackPayload {
    category: String,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    contact: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    meta: Option<FeedbackMeta>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FeedbackResult {
    pub ok: bool,
    pub id: Option<u64>,
}

fn resolve_endpoint() -> String {
    if let Ok(v) = std::env::var("CFY_FEEDBACK_URL") {
        let t = v.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    DEFAULT_FEEDBACK_URL.trim().to_string()
}

/// 脱敏：去掉可能包含订阅链接、节点分享链接或 token 的 URL
fn sanitize_error_context(raw: &str) -> String {
    let re = Regex::new(
        r"(?i)\b(?:https?|vless|vmess|trojan|ss|ssr|hy2|hysteria2|tuic|socks5?)://\S+",
    )
    .unwrap();
    let cleaned = re.replace_all(raw.trim(), "[redacted-url]");
    cleaned.chars().take(MAX_ERROR_CTX_LEN).collect()
}

#[tauri::command]
pub async fn submit_feedback(
    app: tauri::State<'_, AppState>,
    category: String,
    message: String,
    contact: Option<String>,
    include_diag: bool,
    error_context: Option<String>,
) -> Result<FeedbackResult, String> {
    let msg = message.trim();
    if msg.is_empty() {
        return Err(crate::tr!(
            "请先填写问题描述或建议。",
            "Please enter your message first."
        ));
    }
    if msg.chars().count() > MAX_MESSAGE_LEN {
        return Err(crate::tr!(
            "留言内容过长（最多 2000 字）。",
            "Message is too long (max 2000 characters)."
        ));
    }

    let endpoint = resolve_endpoint();
    if endpoint.is_empty() {
        return Err(crate::tr!(
            "留言接口尚未配置。部署 Cloudflare Worker 后，设置环境变量 CFY_FEEDBACK_URL 即可启用。",
            "Feedback endpoint is not configured yet. Deploy the Cloudflare Worker and set CFY_FEEDBACK_URL."
        ));
    }

    let cat = match category.trim() {
        "feedback" | "bug" | "sub" | "route" | "feature" | "other" => category.trim().to_string(),
        _ => "feedback".to_string(),
    };

    let contact = contact
        .map(|c| c.trim().chars().take(MAX_CONTACT_LEN).collect::<String>())
        .filter(|c| !c.is_empty());
    if contact.is_none() {
        return Err(crate::tr!(
            "请填写联系方式，方便开发者回复你。",
            "Please enter your contact info so the developer can reply."
        ));
    }

    let meta = if include_diag {
        let (language, tun_enabled, global_mode, sub_count) = {
            let s = app.settings.lock().unwrap();
            (
                if s.language.is_empty() {
                    "system".to_string()
                } else {
                    s.language.clone()
                },
                s.tun_enabled,
                s.global_mode,
                s.subscriptions.len(),
            )
        };
        let node_count = app.parsed.lock().unwrap().proxies.len();
        let connected = app.connected.load(Ordering::Relaxed);
        let ctx = error_context
            .map(|e| sanitize_error_context(&e))
            .filter(|e| !e.is_empty());

        Some(FeedbackMeta {
            app_name: edition::name().to_string(),
            edition: edition::id().to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            os: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
            language,
            connected,
            tun_enabled,
            global_mode,
            sub_count,
            node_count,
            error_context: ctx,
        })
    } else {
        None
    };

    let payload = FeedbackPayload {
        category: cat,
        message: msg.to_string(),
        contact,
        meta,
    };

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent(format!(
            "ClashForYoung/{} ({})",
            env!("CARGO_PKG_VERSION"),
            edition::id()
        ))
        .build()
        .map_err(|e| e.to_string())?;

    let resp = client
        .post(&endpoint)
        .json(&payload)
        .send()
        .await
        .map_err(|e| {
            crate::tr!(
                "发送失败，请检查网络连接（{e}）。",
                "Failed to send message. Please check your network ({e})."
            )
        })?;

    if !resp.status().is_success() {
        let code = resp.status().as_u16();
        let body = resp.text().await.unwrap_or_default();
        let detail = body.trim().chars().take(120).collect::<String>();
        return Err(if detail.is_empty() {
            crate::tr!(
                "提交失败（HTTP {code}），请稍后再试。",
                "Submission failed (HTTP {code}). Please try again later."
            )
        } else {
            crate::tr!(
                "提交失败（HTTP {code}）：{detail}",
                "Submission failed (HTTP {code}): {detail}"
            )
        });
    }

    let parsed = resp
        .json::<FeedbackResult>()
        .await
        .unwrap_or(FeedbackResult { ok: true, id: None });
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_strips_sensitive_urls() {
        let s = "Failed to fetch https://sub.example.com/api?token=secret123 and vless://uuid@1.2.3.4:443#my";
        let out = sanitize_error_context(s);
        assert!(!out.contains("secret123"));
        assert!(!out.contains("uuid@1.2.3.4"));
        assert!(out.contains("[redacted-url]"));
    }
}
