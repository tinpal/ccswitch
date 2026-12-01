use crate::proxy::content_encoding::{decompress_body_with_limit, get_content_encoding};
use reqwest::{header, Method, StatusCode};
use serde::Deserialize;
use serde_json::Value;
use std::time::Duration;

const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;

#[derive(Deserialize)]
struct Reply {
    success: bool,
    #[serde(default)]
    data: Value,
}

pub(super) async fn api(
    method: Method,
    path: &str,
    account: Option<(i64, &str)>,
    body: Option<Value>,
) -> Result<Value, String> {
    let client = crate::proxy::http_client::no_redirect_for_url(super::SITE)?;
    request(client, method, path, account, body).await
}

#[cfg(windows)]
pub(super) async fn renew_access_token(id: i64, token: &str) -> Result<String, String> {
    // The server replaces the old credential even though this endpoint uses GET.
    let client = crate::proxy::http_client::no_redirect_or_retry()?;
    let data = request(
        client,
        Method::GET,
        "/api/user/token",
        Some((id, token)),
        None,
    )
    .await?;
    replacement_token(data, token)
}

#[cfg(windows)]
fn replacement_token(data: Value, old: &str) -> Result<String, String> {
    match data {
        Value::String(token)
            if token != old
                && !token.starts_with("sk-")
                && super::validate_token(&token).is_ok() =>
        {
            Ok(token)
        }
        _ => Err("AgentRouter 未返回有效的新系统访问令牌".into()),
    }
}

async fn request(
    client: reqwest::Client,
    method: Method,
    path: &str,
    account: Option<(i64, &str)>,
    body: Option<Value>,
) -> Result<Value, String> {
    let mut req = client
        .request(method, format!("{}{path}", super::SITE))
        .header(header::ACCEPT, "application/json")
        .header(header::ACCEPT_ENCODING, "identity")
        .timeout(Duration::from_secs(15));
    if let Some((id, token)) = account {
        req = req
            .header(header::CACHE_CONTROL, "no-cache, no-store")
            .header(header::AUTHORIZATION, token)
            .header("New-API-User", id.to_string());
    }
    if let Some(body) = body {
        req = req.json(&body);
    }
    let mut response = req
        .send()
        .await
        .map_err(|_| format!("AgentRouter 连接失败（{path}），请更换 VPN 节点后重试"))?;
    let status = response.status();
    let headers = response.headers().clone();
    let mut raw = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| response_error(path, "响应读取失败"))?
    {
        if raw.len().saturating_add(chunk.len()) > MAX_BODY_BYTES {
            return Err(response_error(path, "响应数据过大"));
        }
        raw.extend_from_slice(&chunk);
    }
    decode_reply(status, &headers, &raw, path)
}

fn response_error(path: &str, reason: &str) -> String {
    format!("AgentRouter 响应异常（{path}）：{reason}。请更换 VPN 节点后重试。")
}

fn decode_reply(
    status: StatusCode,
    headers: &header::HeaderMap,
    raw: &[u8],
    path: &str,
) -> Result<Value, String> {
    // Shared proxy clients preserve compressed bytes; their callers must decode.
    let decoded = if let Some(encoding) = get_content_encoding(headers) {
        decompress_body_with_limit(&encoding, raw, MAX_BODY_BYTES)
            .map_err(|_| response_error(path, "响应解压失败"))?
            .ok_or_else(|| response_error(path, "响应编码不受支持"))?
    } else {
        raw.to_vec()
    };
    let bytes = decoded
        .strip_prefix(&[0xef, 0xbb, 0xbf])
        .unwrap_or(&decoded);
    let text = String::from_utf8_lossy(bytes);
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let html = content_type.to_ascii_lowercase().contains("text/html")
        || text.trim_start().starts_with('<');
    if html {
        let lower = text.to_ascii_lowercase();
        let verification = [
            "captcha",
            "verification",
            "cf-chl",
            "challenge",
            "正在验证",
            "安全验证",
            "访问验证",
        ]
        .iter()
        .any(|marker| lower.contains(marker));
        return Err(if verification {
            response_error(path, "官网返回网页验证")
        } else {
            response_error(
                path,
                &format!("官网返回网页而非 API 数据，HTTP {}", status.as_u16()),
            )
        });
    }
    if !status.is_success() {
        return Err(format!(
            "AgentRouter HTTP {}（{path}），请检查网络和系统令牌权限",
            status.as_u16()
        ));
    }
    let reply: Reply =
        serde_json::from_slice(bytes).map_err(|_| response_error(path, "API 数据格式异常"))?;
    if !reply.success {
        return Err(format!(
            "AgentRouter 拒绝了操作（{path}），请检查账号、系统令牌和权限"
        ));
    }
    Ok(reply.data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[cfg(windows)]
    #[test]
    fn renewal_accepts_only_a_new_system_access_token() {
        let old = "original-system-access-token";
        assert_eq!(
            replacement_token(Value::String("rotated-system-access-token".into()), old).unwrap(),
            "rotated-system-access-token"
        );
        for invalid in [
            Value::Null,
            Value::String(old.into()),
            Value::String("sk-model-key".into()),
            Value::String("not a header value".into()),
        ] {
            assert!(replacement_token(invalid, old).is_err());
        }
    }

    #[test]
    fn verification_html_with_http_200_is_not_a_json_format_error() {
        let headers = header::HeaderMap::new();
        let error = decode_reply(
            StatusCode::OK,
            &headers,
            b"<!doctype html><html><script src=\"captcha.js\"></script></html>",
            "/api/user/self",
        )
        .unwrap_err();
        assert!(error.contains("网页验证"));
        assert!(error.contains("请更换 VPN 节点后重试"));
        assert!(error.contains("/api/user/self"));
        assert!(!error.contains("格式异常"));
    }

    #[test]
    fn html_with_declared_content_type_has_a_distinct_error() {
        let mut headers = header::HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            header::HeaderValue::from_static("text/html; charset=utf-8"),
        );
        let error = decode_reply(
            StatusCode::OK,
            &headers,
            b"upstream unavailable",
            "/api/token/1",
        )
        .unwrap_err();
        assert!(error.contains("网页而非 API 数据"));
    }

    #[test]
    fn compressed_success_and_empty_mutation_envelopes_are_supported() {
        let mut compressed =
            flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        compressed
            .write_all(br#"{"success":true,"data":{"id":123}}"#)
            .unwrap();
        let mut headers = header::HeaderMap::new();
        headers.insert(
            header::CONTENT_ENCODING,
            header::HeaderValue::from_static("gzip"),
        );
        let data = decode_reply(
            StatusCode::OK,
            &headers,
            &compressed.finish().unwrap(),
            "/api/token/123",
        )
        .unwrap();
        assert_eq!(data["id"], 123);
        assert_eq!(
            decode_reply(
                StatusCode::OK,
                &header::HeaderMap::new(),
                br#"{"success":true,"message":""}"#,
                "/api/token/"
            )
            .unwrap(),
            Value::Null
        );
    }

    #[test]
    fn denied_and_malformed_responses_remain_errors_without_echoing_body() {
        let headers = header::HeaderMap::new();
        let denied = decode_reply(
            StatusCode::OK,
            &headers,
            br#"{"success":false,"message":"sensitive-value"}"#,
            "/api/user/self",
        )
        .unwrap_err();
        assert!(denied.contains("拒绝了操作"));
        assert!(!denied.contains("sensitive-value"));
        let malformed = decode_reply(
            StatusCode::OK,
            &headers,
            b"sensitive-value",
            "/api/user/self",
        )
        .unwrap_err();
        assert!(malformed.contains("API 数据格式异常"));
        assert!(malformed.contains("请更换 VPN 节点后重试"));
        assert!(!malformed.contains("sensitive-value"));
    }
}
