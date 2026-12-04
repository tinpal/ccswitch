use super::Site;
use crate::proxy::content_encoding::{decompress_body_with_limit, get_content_encoding};
use reqwest::{header, Method, StatusCode};
use serde::Deserialize;
use serde_json::Value;
use std::{sync::Mutex, time::Duration};

const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;

#[derive(Deserialize)]
struct Reply {
    success: bool,
    #[serde(default)]
    data: Value,
}

pub(super) async fn api(
    site: Site,
    method: Method,
    path: &str,
    account: Option<(i64, &str)>,
    body: Option<Value>,
) -> Result<Value, String> {
    let client = crate::proxy::http_client::no_redirect_for_url(site.origin())?;
    request(site, client, method, path, account, body).await
}

#[cfg(windows)]
pub(super) async fn renew_access_token(id: i64, token: &str) -> Result<String, String> {
    // The server replaces the old credential even though this endpoint uses GET.
    let client = crate::proxy::http_client::no_redirect_or_retry()?;
    let data = request(
        Site::AgentRouter,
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

// AnyRouter answers a client's first request with a script that sets a
// verification cookie and reloads. Keep the cookie for later requests.
static ANYROUTER_COOKIE: Mutex<Option<String>> = Mutex::new(None);

async fn request(
    site: Site,
    client: reqwest::Client,
    method: Method,
    path: &str,
    account: Option<(i64, &str)>,
    body: Option<Value>,
) -> Result<Value, String> {
    let mut verified = false;
    loop {
        let mut req = client
            .request(method.clone(), format!("{}{path}", site.origin()))
            .header(header::ACCEPT, "application/json")
            .header(header::ACCEPT_ENCODING, "identity")
            .timeout(Duration::from_secs(15));
        if site == Site::AnyRouter {
            let cookie = ANYROUTER_COOKIE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(cookie) = cookie {
                req = req.header(header::COOKIE, cookie);
            }
        }
        if let Some((id, token)) = account {
            let authorization = match site {
                Site::AgentRouter => token.to_owned(),
                Site::AnyRouter => format!("Bearer {token}"),
            };
            req = req
                .header(header::CACHE_CONTROL, "no-cache, no-store")
                .header(header::AUTHORIZATION, authorization)
                .header("New-API-User", id.to_string());
        }
        if let Some(body) = &body {
            req = req.json(body);
        }
        let mut response = req
            .send()
            .await
            .map_err(|_| format!("{} 连接失败（{path}），请更换 VPN 节点后重试", site.label()))?;
        let status = response.status();
        let headers = response.headers().clone();
        let mut raw = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| response_error(site, path, "响应读取失败"))?
        {
            if raw.len().saturating_add(chunk.len()) > MAX_BODY_BYTES {
                return Err(response_error(site, path, "响应数据过大"));
            }
            raw.extend_from_slice(&chunk);
        }
        if site == Site::AnyRouter && !verified {
            if let Some(cookie) = verification_cookie(&headers, &raw) {
                *ANYROUTER_COOKIE.lock().unwrap_or_else(|e| e.into_inner()) = Some(cookie);
                verified = true;
                continue;
            }
        }
        return decode_reply(site, status, &headers, &raw, path);
    }
}

fn decoded_body(headers: &header::HeaderMap, raw: &[u8]) -> Result<Vec<u8>, &'static str> {
    // Shared proxy clients preserve compressed bytes; their callers must decode.
    match get_content_encoding(headers) {
        Some(encoding) => decompress_body_with_limit(&encoding, raw, MAX_BODY_BYTES)
            .map_err(|_| "响应解压失败")?
            .ok_or("响应编码不受支持"),
        None => Ok(raw.to_vec()),
    }
}

fn verification_cookie(headers: &header::HeaderMap, raw: &[u8]) -> Option<String> {
    let body = decoded_body(headers, raw).ok()?;
    let text = String::from_utf8_lossy(&body);
    let seed = text.split_once("var arg1='")?.1.split_once('\'')?.0;
    let mut cookies: Vec<String> = headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .filter_map(|value| value.split(';').next())
        .map(str::trim)
        .filter(|pair| pair.starts_with("acw_tc=") || pair.starts_with("cdn_sec_tc="))
        .map(str::to_owned)
        .collect();
    cookies.push(format!("acw_sc__v2={}", verification_answer(seed)?));
    Some(cookies.join("; "))
}

// The page reorders the 40 hex digits and XORs them with a fixed value.
fn verification_answer(seed: &str) -> Option<String> {
    const ORDER: [usize; 40] = [
        15, 35, 29, 24, 33, 16, 1, 38, 10, 9, 19, 31, 40, 27, 22, 23, 25, 13, 6, 11, 39, 18, 20, 8,
        14, 21, 32, 26, 2, 30, 7, 4, 17, 5, 3, 28, 34, 37, 12, 36,
    ];
    const MASK: &[u8; 40] = b"3000176000856006061501533003690027800375";
    let seed = seed.as_bytes();
    if seed.len() != 40 {
        return None;
    }
    let digit = |byte: u8| (byte as char).to_digit(16);
    let mut answer = String::with_capacity(40);
    for (index, source) in ORDER.iter().enumerate() {
        let value = digit(seed[source - 1])? ^ digit(MASK[index])?;
        answer.push(char::from_digit(value, 16)?);
    }
    Some(answer)
}

fn response_error(site: Site, path: &str, reason: &str) -> String {
    format!(
        "{} 响应异常（{path}）：{reason}。请更换 VPN 节点后重试。",
        site.label()
    )
}

fn decode_reply(
    site: Site,
    status: StatusCode,
    headers: &header::HeaderMap,
    raw: &[u8],
    path: &str,
) -> Result<Value, String> {
    let decoded =
        decoded_body(headers, raw).map_err(|reason| response_error(site, path, reason))?;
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
            response_error(site, path, "官网返回网页验证")
        } else {
            response_error(
                site,
                path,
                &format!("官网返回网页而非 API 数据，HTTP {}", status.as_u16()),
            )
        });
    }
    if !status.is_success() {
        return Err(format!(
            "{} HTTP {}（{path}），请检查网络和系统令牌权限",
            site.label(),
            status.as_u16()
        ));
    }
    let reply: Reply = serde_json::from_slice(bytes)
        .map_err(|_| response_error(site, path, "API 数据格式异常"))?;
    if !reply.success {
        return Err(format!(
            "{} 拒绝了操作（{path}），请检查账号、系统令牌和权限",
            site.label()
        ));
    }
    Ok(reply.data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const ANYROUTER_ANSWER: &str = "6b12dd2d15d5ff1bcb80f791afa4efcc83bd02d0";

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
    fn answers_the_anyrouter_verification_page_and_keeps_its_cookies() {
        let seed = "483C49C2515AD95AA65CF1D2C7FD160AC0B51DF9";
        let answer = verification_answer(seed).unwrap();
        assert_eq!(answer, ANYROUTER_ANSWER);
        assert!(verification_answer("483C").is_none());
        assert!(verification_answer(&"g".repeat(40)).is_none());
        let mut headers = header::HeaderMap::new();
        for cookie in ["acw_tc=abc;path=/;HttpOnly;Max-Age=3600", "other=1;path=/"] {
            headers.append(header::SET_COOKIE, header::HeaderValue::from_static(cookie));
        }
        let page = format!("<html><script>var arg1='{seed}';(function(){{}})()</script>");
        assert_eq!(
            verification_cookie(&headers, page.as_bytes()),
            Some(format!("acw_tc=abc; acw_sc__v2={ANYROUTER_ANSWER}"))
        );
        assert!(verification_cookie(&headers, br#"{"success":true}"#).is_none());
    }

    #[test]
    fn verification_html_with_http_200_is_not_a_json_format_error() {
        let headers = header::HeaderMap::new();
        let error = decode_reply(
            Site::AgentRouter,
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
            Site::AnyRouter,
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
            Site::AgentRouter,
            StatusCode::OK,
            &headers,
            &compressed.finish().unwrap(),
            "/api/token/123",
        )
        .unwrap();
        assert_eq!(data["id"], 123);
        assert_eq!(
            decode_reply(
                Site::AgentRouter,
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
            Site::AgentRouter,
            StatusCode::OK,
            &headers,
            br#"{"success":false,"message":"sensitive-value"}"#,
            "/api/user/self",
        )
        .unwrap_err();
        assert!(denied.contains("拒绝了操作"));
        assert!(!denied.contains("sensitive-value"));
        let malformed = decode_reply(
            Site::AgentRouter,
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
