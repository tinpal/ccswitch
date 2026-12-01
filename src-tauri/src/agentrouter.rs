use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashSet},
    path::PathBuf,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;
use uuid::Uuid;

#[cfg(windows)]
mod chrome_login;
mod http_api;
use http_api::api;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LoginProvider {
    Github,
    Linuxdo,
}

impl LoginProvider {
    fn from_account_name(name: &str) -> Option<Self> {
        let (prefix, suffix) = name.trim().split_once('_')?;
        if suffix.is_empty() {
            return None;
        }
        if prefix.eq_ignore_ascii_case("github") {
            Some(Self::Github)
        } else if prefix.eq_ignore_ascii_case("linuxdo") {
            Some(Self::Linuxdo)
        } else {
            None
        }
    }
}

pub const ACTIVE_KEY: &str = "ccswitch-agentrouter-active";
const SITE: &str = "https://agentrouter.org";
const LOW: &str = "AgentRouter 账号余额低于阈值。请在授权中心选择另一个账号。";

#[derive(Clone, Serialize, Deserialize)]
pub struct Account {
    id: i64,
    name: String,
    balance: f64,
    updated: i64,
    key_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    login: Option<LoginProvider>,
}

#[derive(Default, Serialize, Deserialize)]
pub struct Accounts {
    accounts: BTreeMap<i64, Account>,
    active: Option<i64>,
    threshold: f64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    chrome_profiles: BTreeMap<i64, Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_chrome: Option<Uuid>,
}

impl Accounts {
    // Earlier releases used the verified AgentRouter user ID as the directory.
    fn chrome_profile(&self, id: i64) -> String {
        self.chrome_profiles
            .get(&id)
            .map(ToString::to_string)
            .unwrap_or_else(|| id.to_string())
    }
}

struct CachedKey {
    key: Result<String, String>,
    until: Instant,
}

static CACHE: Mutex<Option<CachedKey>> = Mutex::const_new(None);

fn local_dir() -> Result<PathBuf, String> {
    Ok(dirs::data_local_dir()
        .ok_or("找不到本机数据目录")?
        .join("com.ccswitch.desktop")
        .join("agentrouter"))
}

fn store_path() -> Result<PathBuf, String> {
    Ok(local_dir()?.join("accounts.json"))
}

fn read() -> Result<Accounts, String> {
    let path = store_path()?;
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Accounts::default()),
        Err(e) => Err(e.to_string()),
    }
}

fn save(state: &Accounts) -> Result<(), String> {
    crate::config::write_json_file_private(&store_path()?, state).map_err(|e| e.to_string())
}

#[cfg(windows)]
fn credential(id: i64, change: Option<Option<&str>>) -> Result<String, String> {
    use crate::services::skill_repo_tokens::wincred;
    let target = format!("cc-switch-agentrouter:{id}");
    match change {
        Some(Some(token)) => wincred::write(&target, &id.to_string(), token).map(|_| String::new()),
        Some(None) => wincred::delete(&target).map(|_| String::new()),
        None => wincred::read(&target)
            .and_then(|v| v.ok_or_else(|| anyhow::anyhow!("请重新导入此账号的系统令牌"))),
    }
    .map_err(|e| e.to_string())
}

#[cfg(not(windows))]
fn credential(_: i64, _: Option<Option<&str>>) -> Result<String, String> {
    Err("此版本的 AgentRouter 账号管理需要 Windows".into())
}

#[cfg(windows)]
#[derive(Serialize, Deserialize)]
struct NewCredentials {
    id: i64,
    token: String,
}

#[cfg(windows)]
fn pending_credentials(
    ticket: Uuid,
    change: Option<Option<&NewCredentials>>,
) -> Result<Option<NewCredentials>, String> {
    use crate::services::skill_repo_tokens::wincred;
    let target = format!("cc-switch-agentrouter-pending:{ticket}");
    match change {
        Some(Some(credentials)) => {
            let value = serde_json::to_string(credentials).map_err(|_| "待关联凭据保存异常")?;
            wincred::write(&target, &credentials.id.to_string(), &value)
                .map_err(|e| e.to_string())?;
            Ok(None)
        }
        Some(None) => {
            wincred::delete(&target).map_err(|e| e.to_string())?;
            Ok(None)
        }
        None => {
            let value = wincred::read(&target).map_err(|e| e.to_string())?;
            value
                .map(|value| {
                    let credentials: NewCredentials = serde_json::from_str(&value)
                        .map_err(|_| "待关联凭据读取异常，请使用手动关联")?;
                    validate_token(&credentials.token)?;
                    if credentials.id <= 0 {
                        return Err("待关联凭据中的用户 ID 无效".into());
                    }
                    Ok(credentials)
                })
                .transpose()
        }
    }
}

#[cfg(windows)]
fn check_auto_connection(ticket: Uuid, id: Option<i64>) -> Result<(), String> {
    let state = read()?;
    chrome_login::verify_pending_account(
        ticket,
        state.pending_chrome,
        id.is_some_and(|id| state.accounts.contains_key(&id)),
    )
}

#[cfg(windows)]
fn clear_pending_credentials(ticket: Uuid) {
    if pending_credentials(ticket, Some(None)).is_err() {
        log::warn!("AgentRouter 待关联凭据清理失败");
    }
}

async fn balance(id: i64, token: &str) -> Result<(String, f64), String> {
    let (user, status) = tokio::try_join!(
        api(Method::GET, "/api/user/self", Some((id, token)), None),
        api(Method::GET, "/api/status", None, None)
    )?;
    if user["id"].as_i64() != Some(id) {
        return Err("系统令牌与用户 ID 不匹配".into());
    }
    let unit = status["quota_per_unit"]
        .as_f64()
        .filter(|n| *n > 0.)
        .ok_or("网站缺少额度单位")?;
    let value = user["quota"].as_f64().ok_or("网站缺少账号余额")? / unit;
    Ok((
        user["username"]
            .as_str()
            .unwrap_or("AgentRouter")
            .to_owned(),
        value,
    ))
}

#[derive(Deserialize, Serialize)]
pub struct Key {
    id: i64,
    name: String,
    status: i64,
    expired_time: i64,
    unlimited_quota: bool,
    #[serde(default)]
    key: String,
}

impl Key {
    fn usable(&self) -> bool {
        self.status == 1
            && (self.expired_time == -1 || self.expired_time > chrono::Utc::now().timestamp())
    }
    fn secret(&self) -> Result<String, String> {
        let raw = self.key.trim().trim_start_matches("sk-");
        if raw.is_empty() || raw.contains(['*', '•', '…']) {
            return Err("站点未返回完整 API Key，可在官网令牌页核对".into());
        }
        Ok(format!("sk-{raw}"))
    }
}

async fn keys(id: i64, token: &str) -> Result<Vec<Key>, String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for page in 1..=1000 {
        let data = api(
            Method::GET,
            &format!("/api/token/?p={page}&size=100"),
            Some((id, token)),
            None,
        )
        .await?;
        let list = data["items"]
            .as_array()
            .or_else(|| data.as_array())
            .ok_or("令牌列表格式异常")?;
        for item in list {
            let key: Key = serde_json::from_value(item.clone()).map_err(|_| "令牌字段不完整")?;
            if !seen.insert(key.id) {
                return Err("令牌列表在读取时发生变化，请刷新".into());
            }
            out.push(key);
        }
        if let Some(total) = data["total"].as_u64() {
            if out.len() as u64 >= total {
                return Ok(out);
            }
            if list.is_empty() {
                return Err("站点返回的令牌列表不完整".into());
            }
        } else if list.len() < 100 {
            return Ok(out);
        }
    }
    Err("令牌分页超过读取上限".into())
}

async fn key_by_id(id: i64, token: &str, key_id: i64) -> Result<Key, String> {
    let value = api(
        Method::GET,
        &format!("/api/token/{key_id}"),
        Some((id, token)),
        None,
    )
    .await?;
    let key: Key = serde_json::from_value(value).map_err(|_| "站点返回的 Key 详情不完整")?;
    if key.id != key_id {
        return Err("站点返回的 Key ID 不一致".into());
    }
    Ok(key)
}

fn main_window(window: &tauri::WebviewWindow) -> Result<(), String> {
    if window.label() != "main" {
        return Err("请从 CC Switch 主窗口操作".into());
    }
    Ok(())
}

#[derive(Serialize)]
pub struct AccountList {
    #[serde(flatten)]
    state: Accounts,
    named_logins: BTreeMap<i64, LoginProvider>,
}

#[tauri::command]
pub async fn agentrouter_accounts(window: tauri::WebviewWindow) -> Result<AccountList, String> {
    main_window(&window)?;
    let state = read()?;
    let named_logins = state
        .accounts
        .values()
        .filter_map(|a| LoginProvider::from_account_name(&a.name).map(|login| (a.id, login)))
        .collect();
    Ok(AccountList {
        state,
        named_logins,
    })
}

#[cfg(windows)]
fn installed_chrome() -> Option<PathBuf> {
    use winreg::{
        enums::{
            HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY,
        },
        RegKey,
    };

    let app_path = r"Software\Microsoft\Windows\CurrentVersion\App Paths\chrome.exe";
    for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
            let path = RegKey::predef(hive)
                .open_subkey_with_flags(app_path, KEY_READ | view)
                .and_then(|key| key.get_value::<String, _>(""));
            if let Ok(value) = path {
                let exe = PathBuf::from(value.trim().trim_matches('"'));
                if exe.is_absolute() && exe.is_file() {
                    return Some(exe);
                }
            }
        }
    }

    [
        "LOCALAPPDATA",
        "ProgramW6432",
        "ProgramFiles",
        "ProgramFiles(x86)",
    ]
    .into_iter()
    .filter_map(std::env::var_os)
    .map(|dir| PathBuf::from(dir).join(r"Google\Chrome\Application\chrome.exe"))
    .find(|exe| exe.is_absolute() && exe.is_file())
}

#[tauri::command]
pub async fn agentrouter_login(
    window: tauri::WebviewWindow,
    id: Option<i64>,
) -> Result<Option<i64>, String> {
    main_window(&window)?;
    #[cfg(windows)]
    {
        static CONNECT: Mutex<()> = Mutex::const_new(());
        let _one = CONNECT.try_lock().map_err(|_| "已有 Chrome 登录正在进行")?;
        let chrome = installed_chrome()
            .ok_or("找不到已安装的 Google Chrome，可点「用默认浏览器打开官网」继续。")?;
        let profile = {
            let _lock = CACHE.lock().await;
            let mut state = read()?;
            match id {
                Some(id) => {
                    if !state.accounts.contains_key(&id) {
                        return Err("账号已移除".into());
                    }
                    state.chrome_profile(id)
                }
                None => {
                    let ticket = *state.pending_chrome.get_or_insert_with(Uuid::new_v4);
                    save(&state)?;
                    ticket.to_string()
                }
            }
        };
        if id.is_some() {
            chrome_login::open_personal(&chrome, &profile)?;
            return Ok(None);
        }
        let ticket = Uuid::parse_str(&profile).map_err(|_| "待关联窗口标识无效")?;
        check_auto_connection(ticket, None)?;
        let credentials = match pending_credentials(ticket, None)? {
            Some(credentials) => credentials,
            None => tauri::async_runtime::spawn_blocking(move || {
                chrome_login::connect_new_account(chrome, ticket, |id| {
                    check_auto_connection(ticket, id)
                })
            })
            .await
            .map_err(|_| "Chrome 自动关联任务未能完成")??,
        };
        let mut cache = CACHE.lock().await;
        check_auto_connection(ticket, Some(credentials.id))?;
        // Keep a generated token in secure storage if an API/WAF failure prevents
        // validation. Retrying uses it instead of rotating the website token again.
        pending_credentials(ticket, Some(Some(&credentials)))?;
        let mut state = read()?;
        import_account(&mut state, credentials.id, &credentials.token, Some(ticket)).await?;
        *cache = None;
        Ok(Some(credentials.id))
    }
    #[cfg(not(windows))]
    {
        let _ = id;
        Err("请使用默认浏览器打开 AgentRouter 官网。".into())
    }
}

#[tauri::command]
pub async fn agentrouter_start_claim_login(
    window: tauri::WebviewWindow,
    id: i64,
    login: Option<LoginProvider>,
) -> Result<(), String> {
    main_window(&window)?;
    #[cfg(windows)]
    {
        static LOGIN: Mutex<()> = Mutex::const_new(());
        let _one_click = LOGIN.try_lock().map_err(|_| "已有登录窗口正在打开")?;
        let chrome = installed_chrome().ok_or("找不到本机 Google Chrome")?;
        let (login, profile) = {
            let _lock = CACHE.lock().await;
            let mut state = read()?;
            let account = state.accounts.get_mut(&id).ok_or("账号已移除")?;
            let resolved = LoginProvider::from_account_name(&account.name)
                .or(login)
                .or(account.login)
                .ok_or("请为此账号选择 GitHub 或 LinuxDO")?;
            if account.login != Some(resolved) {
                account.login = Some(resolved);
                save(&state)?;
            }
            (resolved, state.chrome_profile(id))
        };
        return tauri::async_runtime::spawn_blocking(move || {
            chrome_login::open(chrome, &profile, login)
        })
        .await
        .map_err(|e| format!("打开 Chrome 登录窗口失败：{e}"))?;
    }
    #[cfg(not(windows))]
    {
        let _ = (id, login);
        Err("此功能需要 Windows 版 Chrome".into())
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Action {
    Import { id: i64, token: String },
    AbandonLogin { ticket: Uuid },
    Refresh { id: i64 },
    Keys { id: i64 },
    Reveal { id: i64, key_id: i64 },
    Create { id: i64, name: String },
    Delete { id: i64, key_id: i64 },
    Select { id: i64, key_id: i64 },
    Bind { id: i64, key_id: i64 },
    Unbind { id: i64 },
    Remove { id: i64 },
    Threshold { value: f64 },
}

fn validate_token(token: &str) -> Result<(), String> {
    if token.is_empty() || token.len() > 2048 || !token.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("请输入官网生成的系统访问令牌".into());
    }
    Ok(())
}

async fn import_account(
    state: &mut Accounts,
    id: i64,
    token: &str,
    ticket: Option<Uuid>,
) -> Result<(), String> {
    validate_token(token)?;
    if id <= 0 {
        return Err("用户 ID 无效".into());
    }
    if let Some(ticket) = ticket {
        if state.pending_chrome != Some(ticket)
            || state
                .chrome_profiles
                .iter()
                .any(|(owner, profile)| *profile == ticket && *owner != id)
        {
            return Err("此 Chrome 登录窗口已关联或已放弃，请重新打开登录窗口".into());
        }
    }
    let (name, balance) = balance(id, token).await?;
    let previous = state.accounts.get(&id);
    let account = Account {
        id,
        name,
        balance,
        updated: chrono::Utc::now().timestamp(),
        key_id: previous.and_then(|a| a.key_id),
        login: previous.and_then(|a| a.login),
    };
    #[cfg(windows)]
    let old =
        crate::services::skill_repo_tokens::wincred::read(&format!("cc-switch-agentrouter:{id}"))
            .map_err(|e| e.to_string())?;
    #[cfg(not(windows))]
    let old: Option<String> = None;
    credential(id, Some(Some(token)))?;
    state.accounts.insert(id, account);
    if let Some(ticket) = ticket {
        state.chrome_profiles.insert(id, ticket);
        state.pending_chrome = None;
    }
    if let Err(e) = save(state) {
        credential(id, Some(old.as_deref()))?;
        return Err(e);
    }
    #[cfg(windows)]
    if let Some(ticket) = ticket {
        clear_pending_credentials(ticket);
    }
    Ok(())
}

#[tauri::command]
pub async fn agentrouter_finish_login(
    window: tauri::WebviewWindow,
    ticket: Uuid,
    token: String,
    id: Option<i64>,
) -> Result<i64, String> {
    main_window(&window)?;
    validate_token(token.trim())?;
    if read()?.pending_chrome != Some(ticket) {
        return Err("待关联的 Chrome 窗口已变更".into());
    }
    #[cfg(windows)]
    {
        let id = match id {
            Some(id) => id,
            None => {
                let chrome = installed_chrome().ok_or("找不到 Google Chrome")?;
                tauri::async_runtime::spawn_blocking(move || {
                    chrome_login::account_id(&chrome, ticket)
                })
                .await
                .map_err(|e| e.to_string())??
            }
        };
        let mut cache = CACHE.lock().await;
        let mut state = read()?;
        import_account(&mut state, id, token.trim(), Some(ticket)).await?;
        *cache = None;
        Ok(id)
    }
    #[cfg(not(windows))]
    {
        let _ = id;
        Err("此功能需要 Windows 版 Chrome".into())
    }
}

#[tauri::command]
pub async fn agentrouter_manage(
    window: tauri::WebviewWindow,
    action: Action,
) -> Result<Value, String> {
    main_window(&window)?;
    let mut cache = CACHE.lock().await;
    *cache = None;
    let mut state = read()?;
    match action {
        Action::Threshold { value } => {
            if !value.is_finite() || value < 0. {
                return Err("阈值必须是非负数".into());
            }
            state.threshold = value;
        }
        Action::Import { id, token } => {
            import_account(&mut state, id, token.trim(), None).await?;
            return Ok(Value::Null);
        }
        Action::AbandonLogin { ticket } => {
            if state.pending_chrome != Some(ticket) {
                return Err("待关联的窗口已变更".into());
            }
            state.pending_chrome = None;
            save(&state)?;
            #[cfg(windows)]
            clear_pending_credentials(ticket);
            return Ok(Value::Null);
        }
        Action::Remove { id } => {
            state.accounts.remove(&id);
            if state.active == Some(id) {
                state.active = None;
            }
            save(&state)?;
            credential(id, Some(None))?;
            return Ok(Value::Null);
        }
        Action::Unbind { id } => {
            state.accounts.get_mut(&id).ok_or("账号已移除")?.key_id = None;
            if state.active == Some(id) {
                state.active = None;
            }
        }
        op => {
            let activate = matches!(&op, Action::Select { .. });
            let id = match &op {
                Action::Refresh { id }
                | Action::Keys { id }
                | Action::Reveal { id, .. }
                | Action::Create { id, .. }
                | Action::Delete { id, .. }
                | Action::Bind { id, .. }
                | Action::Select { id, .. } => *id,
                _ => unreachable!(),
            };
            let account = state.accounts.get_mut(&id).ok_or("账号已移除")?;
            let token = credential(id, None)?;
            match op {
                Action::Refresh { .. } => {
                    (account.name, account.balance) = balance(id, &token).await?;
                    account.updated = chrono::Utc::now().timestamp();
                }
                Action::Keys { .. } => {
                    let mut list = keys(id, &token).await?;
                    for key in &mut list {
                        key.key.clear();
                    }
                    return serde_json::to_value(list).map_err(|e| e.to_string());
                }
                Action::Reveal { key_id, .. } => {
                    return Ok(json!(key_by_id(id, &token, key_id).await?.secret()?));
                }
                Action::Create { name, .. } => {
                    let name = name.trim();
                    if name.is_empty() || name.chars().count() > 30 {
                        return Err("Key 名称需为 1 至 30 个字符".into());
                    }
                    api(Method::POST, "/api/token/", Some((id,&token)), Some(json!({
                        "name":name, "unlimited_quota":true, "remain_quota":0, "expired_time":-1,
                        "model_limits_enabled":false, "model_limits":"", "allow_ips":""
                    }))).await?;
                    return Ok(Value::Null);
                }
                Action::Delete { key_id, .. } => {
                    if key_id <= 0 {
                        return Err("Key ID 无效".into());
                    }
                    api(
                        Method::DELETE,
                        &format!("/api/token/{key_id}/"),
                        Some((id, &token)),
                        None,
                    )
                    .await?;
                    if account.key_id == Some(key_id) {
                        account.key_id = None;
                        if state.active == Some(id) {
                            state.active = None;
                        }
                    }
                }
                Action::Select { key_id, .. } | Action::Bind { key_id, .. } => {
                    let key = key_by_id(id, &token, key_id).await?;
                    if !key.usable() {
                        return Err("所选 Key 已停用或过期".into());
                    }
                    key.secret()?;
                    (account.name, account.balance) = balance(id, &token).await?;
                    account.updated = chrono::Utc::now().timestamp();
                    if activate && (account.balance < state.threshold || account.balance <= 0.) {
                        save(&state)?;
                        return Err(LOW.into());
                    }
                    account.key_id = Some(key_id);
                    if activate
                        || (state.active.is_none()
                            && account.balance >= state.threshold
                            && account.balance > 0.)
                    {
                        state.active = Some(id);
                    }
                }
                _ => unreachable!(),
            }
        }
    }
    save(&state)?;
    Ok(Value::Null)
}

pub fn site_url(raw: &str) -> bool {
    url::Url::parse(raw).is_ok_and(|u| {
        u.origin().ascii_serialization() == SITE
            && u.username().is_empty()
            && u.password().is_none()
    })
}

async fn candidate(account: &mut Account, threshold: f64) -> Result<Option<CachedKey>, String> {
    let id = account.id;
    let key_id = account.key_id.ok_or("此账号尚未绑定 Key")?;
    let token = credential(id, None)?;
    let (name, amount) = balance(id, &token).await?;
    account.name = name;
    account.balance = amount;
    account.updated = chrono::Utc::now().timestamp();
    if amount <= 0. || amount < threshold {
        return Ok(None);
    }
    let key = key_by_id(id, &token, key_id).await?;
    if !key.usable() {
        return Err("已绑定的 Key 已失效，请在授权中心重新绑定".into());
    }
    let ttl = if key.expired_time > 0 {
        (key.expired_time - chrono::Utc::now().timestamp()).clamp(0, 15) as u64
    } else {
        15
    };
    Ok(Some(CachedKey {
        key: Ok(key.secret()?),
        until: Instant::now() + Duration::from_secs(ttl),
    }))
}

async fn choose(state: &mut Accounts) -> Result<CachedKey, String> {
    let mut ids: Vec<_> = state
        .accounts
        .values()
        .filter(|a| a.key_id.is_some())
        .map(|a| a.id)
        .collect();
    // Keep the active account until its own balance crosses the configured limit.
    // BTreeMap gives eligible replacements a stable order across restarts.
    ids.sort_by_key(|id| (Some(*id) != state.active, *id));
    if ids.is_empty() {
        return Err("请在授权中心为至少一个 AgentRouter 账号绑定 Key".into());
    }
    let mut issues = Vec::new();
    for id in ids {
        let account = state.accounts.get_mut(&id).ok_or("账号已移除")?;
        match candidate(account, state.threshold).await {
            Ok(Some(key)) => {
                state.active = Some(id);
                return Ok(key);
            }
            Ok(None) => {}
            // An unknown balance is not a low-balance signal for the active account.
            Err(e) if Some(id) == state.active => return Err(format!("AgentRouter #{id}：{e}")),
            Err(e) => issues.push(format!("#{id}：{e}")),
        }
    }
    if issues.is_empty() {
        Err("调度池所有账号的余额都已耗尽或低于阈值".into())
    } else {
        Err(format!("没有可接替的账号。{}", issues.join("；")))
    }
}

pub async fn resolve(url: &str) -> Result<String, String> {
    if !site_url(url) {
        return Err("AgentRouter 绑定仅可用于官网 HTTPS 地址".into());
    }
    let mut cache = CACHE.lock().await;
    if let Some(hit) = cache.as_ref().filter(|hit| hit.until > Instant::now()) {
        return hit.key.clone();
    }
    let mut state = read()?;
    let selection = choose(&mut state).await;
    save(&state)?;
    let hit = selection.unwrap_or_else(|error| CachedKey {
        key: Err(error),
        until: Instant::now() + Duration::from_secs(5),
    });
    let result = hit.key.clone();
    *cache = Some(hit);
    result
}
