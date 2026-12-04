use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashSet},
    path::PathBuf,
};
use tokio::sync::Mutex;
use uuid::Uuid;

#[cfg(windows)]
mod chrome_login;
mod http_api;
#[cfg(windows)]
mod renewal;
use http_api::api;
#[cfg(windows)]
pub(crate) use renewal::start as start_token_renewal;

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

/// The relay sites whose accounts are managed here. They run the same console API.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Site {
    #[default]
    AgentRouter,
    AnyRouter,
}

impl Site {
    const ALL: [Self; 2] = [Self::AgentRouter, Self::AnyRouter];

    /// The provider API key placeholder which selects the active account of a site.
    pub fn from_active_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|site| site.active_key() == key)
    }

    pub fn active_key(self) -> &'static str {
        match self {
            Self::AgentRouter => "ccswitch-agentrouter-active",
            Self::AnyRouter => "ccswitch-anyrouter-active",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::AgentRouter => "AgentRouter",
            Self::AnyRouter => "AnyRouter",
        }
    }

    // Names the local data directory and the Credential Manager entries.
    fn slug(self) -> &'static str {
        match self {
            Self::AgentRouter => "agentrouter",
            Self::AnyRouter => "anyrouter",
        }
    }

    fn origin(self) -> &'static str {
        match self {
            Self::AgentRouter => "https://agentrouter.org",
            Self::AnyRouter => "https://anyrouter.top",
        }
    }

    pub fn owns(self, raw: &str) -> bool {
        url::Url::parse(raw).is_ok_and(|u| {
            u.origin().ascii_serialization() == self.origin()
                && u.username().is_empty()
                && u.password().is_none()
        })
    }
}

// Browser automation and scheduled renewal exist for AgentRouter only.
#[cfg(windows)]
const AR: Site = Site::AgentRouter;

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

pub(crate) struct AccountRoute {
    pub site: Site,
    pub account_id: i64,
    pub key: String,
}

static ACCOUNTS_LOCK: Mutex<()> = Mutex::const_new(());
#[cfg(windows)]
static CHROME_LOGIN_LOCK: Mutex<()> = Mutex::const_new(());
#[cfg(windows)]
static TOKEN_RENEWAL_LOCK: Mutex<()> = Mutex::const_new(());

fn local_dir(site: Site) -> Result<PathBuf, String> {
    Ok(dirs::data_local_dir()
        .ok_or("找不到本机数据目录")?
        .join("com.ccswitch.desktop")
        .join(site.slug()))
}

fn store_path(site: Site) -> Result<PathBuf, String> {
    Ok(local_dir(site)?.join("accounts.json"))
}

fn read(site: Site) -> Result<Accounts, String> {
    let path = store_path(site)?;
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Accounts::default()),
        Err(e) => Err(e.to_string()),
    }
}

fn save(site: Site, state: &Accounts) -> Result<(), String> {
    crate::config::write_json_file_private(&store_path(site)?, state).map_err(|e| e.to_string())
}

#[cfg(windows)]
fn credential_target(site: Site, id: i64) -> String {
    format!("cc-switch-{}:{id}", site.slug())
}

#[cfg(windows)]
fn credential(site: Site, id: i64, change: Option<Option<&str>>) -> Result<String, String> {
    use crate::services::skill_repo_tokens::wincred;
    let target = credential_target(site, id);
    match change {
        Some(Some(token)) => wincred::write(&target, &id.to_string(), token).map(|_| String::new()),
        Some(None) => wincred::delete(&target).map(|_| String::new()),
        None => wincred::read(&target)
            .and_then(|v| v.ok_or_else(|| anyhow::anyhow!("请重新导入此账号的系统令牌"))),
    }
    .map_err(|e| e.to_string())
}

#[cfg(not(windows))]
fn credential(_: Site, _: i64, _: Option<Option<&str>>) -> Result<String, String> {
    Err("此版本的账号管理需要 Windows".into())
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
    let target = format!("cc-switch-agentrouter-pending:{ticket}");
    stored_credentials(&target, change)
}

#[cfg(windows)]
fn browser_credentials(
    id: i64,
    change: Option<Option<&NewCredentials>>,
) -> Result<Option<NewCredentials>, String> {
    stored_credentials(
        &format!("cc-switch-agentrouter-browser-renewal:{id}"),
        change,
    )
}

#[cfg(windows)]
fn stored_credentials(
    target: &str,
    change: Option<Option<&NewCredentials>>,
) -> Result<Option<NewCredentials>, String> {
    use crate::services::skill_repo_tokens::wincred;
    match change {
        Some(Some(credentials)) => {
            let value = serde_json::to_string(credentials).map_err(|_| "待关联凭据保存异常")?;
            wincred::write(target, &credentials.id.to_string(), &value)
                .map_err(|e| e.to_string())?;
            Ok(None)
        }
        Some(None) => {
            wincred::delete(target).map_err(|e| e.to_string())?;
            Ok(None)
        }
        None => {
            let value = wincred::read(target).map_err(|e| e.to_string())?;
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
    let state = read(AR)?;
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

async fn account_user(site: Site, id: i64, token: &str) -> Result<Value, String> {
    let user = api(site, Method::GET, "/api/user/self", Some((id, token)), None).await?;
    if user["id"].as_i64() != Some(id) {
        return Err("系统令牌与用户 ID 不匹配".into());
    }
    Ok(user)
}

async fn balance(site: Site, id: i64, token: &str) -> Result<(String, f64), String> {
    let (user, status) = tokio::try_join!(
        account_user(site, id, token),
        api(site, Method::GET, "/api/status", None, None)
    )?;
    let unit = status["quota_per_unit"]
        .as_f64()
        .filter(|n| *n > 0.)
        .ok_or("网站缺少额度单位")?;
    let value = user["quota"].as_f64().ok_or("网站缺少账号余额")? / unit;
    Ok((
        user["username"].as_str().unwrap_or(site.label()).to_owned(),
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
        full_key(&self.key)
    }
}

fn full_key(raw: &str) -> Result<String, String> {
    let raw = raw.trim().trim_start_matches("sk-");
    if raw.is_empty() || raw.contains(['*', '•', '…']) {
        return Err("站点未返回完整 API Key，可在官网令牌页核对".into());
    }
    Ok(format!("sk-{raw}"))
}

// AnyRouter masks the key in token details and serves it from its own endpoint.
async fn key_secret(site: Site, id: i64, token: &str, key: &Key) -> Result<String, String> {
    match key.secret() {
        Err(_) if site == Site::AnyRouter => {
            let data = api(
                site,
                Method::POST,
                &format!("/api/token/{}/key", key.id),
                Some((id, token)),
                None,
            )
            .await?;
            full_key(data.as_str().or_else(|| data["key"].as_str()).unwrap_or(""))
        }
        secret => secret,
    }
}

async fn keys(site: Site, id: i64, token: &str) -> Result<Vec<Key>, String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for page in 1..=1000 {
        let data = api(
            site,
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

async fn key_by_id(site: Site, id: i64, token: &str, key_id: i64) -> Result<Key, String> {
    let value = api(
        site,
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
pub async fn agentrouter_accounts(
    window: tauri::WebviewWindow,
    site: Option<Site>,
) -> Result<AccountList, String> {
    main_window(&window)?;
    let state = read(site.unwrap_or_default())?;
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
    site: Option<Site>,
) -> Result<Option<i64>, String> {
    main_window(&window)?;
    let site = site.unwrap_or_default();
    #[cfg(windows)]
    {
        let _one = CHROME_LOGIN_LOCK
            .try_lock()
            .map_err(|_| "已有 Chrome 登录正在进行")?;
        let chrome = installed_chrome()
            .ok_or("找不到已安装的 Google Chrome，可点「用默认浏览器打开官网」继续。")?;
        let profile = {
            let _lock = ACCOUNTS_LOCK.lock().await;
            let mut state = read(site)?;
            match id {
                Some(id) => {
                    if !state.accounts.contains_key(&id) {
                        return Err("账号已移除".into());
                    }
                    state.chrome_profile(id)
                }
                None => {
                    let ticket = *state.pending_chrome.get_or_insert_with(Uuid::new_v4);
                    save(site, &state)?;
                    ticket.to_string()
                }
            }
        };
        // AnyRouter accounts are associated by pasting the access token.
        if id.is_some() || site != AR {
            chrome_login::open_personal(&chrome, site, &profile)?;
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
        let _lock = ACCOUNTS_LOCK.lock().await;
        check_auto_connection(ticket, Some(credentials.id))?;
        // Keep a generated token in secure storage if an API/WAF failure prevents
        // validation. Retrying uses it instead of rotating the website token again.
        pending_credentials(ticket, Some(Some(&credentials)))?;
        let mut state = read(AR)?;
        import_account(
            AR,
            &mut state,
            credentials.id,
            &credentials.token,
            Some(ticket),
        )
        .await?;
        Ok(Some(credentials.id))
    }
    #[cfg(not(windows))]
    {
        let _ = id;
        Err(format!("请使用默认浏览器打开 {} 官网。", site.label()))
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
        let _one_click = CHROME_LOGIN_LOCK
            .try_lock()
            .map_err(|_| "已有登录窗口正在打开")?;
        let chrome = installed_chrome().ok_or("找不到本机 Google Chrome")?;
        let (login, profile) = {
            let _lock = ACCOUNTS_LOCK.lock().await;
            let mut state = read(AR)?;
            let account = state.accounts.get_mut(&id).ok_or("账号已移除")?;
            let resolved = LoginProvider::from_account_name(&account.name)
                .or(login)
                .or(account.login)
                .ok_or("请为此账号选择 GitHub 或 LinuxDO")?;
            if account.login != Some(resolved) {
                account.login = Some(resolved);
                save(AR, &state)?;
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

#[tauri::command]
pub async fn agentrouter_get_token(
    window: tauri::WebviewWindow,
    id: i64,
    login: Option<LoginProvider>,
) -> Result<i64, String> {
    main_window(&window)?;
    #[cfg(windows)]
    {
        let _one = CHROME_LOGIN_LOCK
            .try_lock()
            .map_err(|_| "已有 Chrome 登录正在进行")?;
        // Browser generation must not race a scheduled API renewal of the same token.
        let _renewal = TOKEN_RENEWAL_LOCK.lock().await;
        let chrome = installed_chrome().ok_or("找不到本机 Google Chrome")?;
        let (profile, login) = {
            let _lock = ACCOUNTS_LOCK.lock().await;
            let mut state = read(AR)?;
            let account = state.accounts.get_mut(&id).ok_or("账号已移除")?;
            let resolved = LoginProvider::from_account_name(&account.name)
                .or(login)
                .or(account.login)
                .ok_or("请为此账号选择 GitHub 或 LinuxDO")?;
            account.login = Some(resolved);
            save(AR, &state)?;
            (state.chrome_profile(id), resolved)
        };
        let expected_profile = profile.clone();
        let check_account = move |actual: Option<i64>| {
            let state = read(AR)?;
            if !state.accounts.contains_key(&id) || state.chrome_profile(id) != expected_profile {
                return Err("账号已移除或专用 Chrome 资料已变更，获取 token 已停止".into());
            }
            if actual.is_some_and(|actual| actual != id) {
                return Err(
                    "Chrome 登录的账号与所选账号不匹配，请登录所选账号后重试获取 token。".into(),
                );
            }
            Ok(())
        };
        check_account(None)?;
        let mut saved_credentials = browser_credentials(id, None)?;
        if saved_credentials.as_ref().is_some_and(|saved| {
            credential(AR, id, None).is_ok_and(|current| current == saved.token)
        }) {
            browser_credentials(id, Some(None))?;
            saved_credentials = None;
        }
        let credentials = match saved_credentials {
            Some(credentials) if credentials.id == id => credentials,
            Some(_) => return Err("暂存令牌的账号不匹配，获取 token 已停止".into()),
            None => {
                let expected_profile = profile.clone();
                tauri::async_runtime::spawn_blocking(move || {
                    chrome_login::refresh_account_token(
                        chrome,
                        expected_profile,
                        id,
                        login,
                        check_account,
                    )
                })
                .await
                .map_err(|_| "Chrome 获取 token 任务未能完成")??
            }
        };
        let _lock = ACCOUNTS_LOCK.lock().await;
        let mut state = read(AR)?;
        if !state.accounts.contains_key(&id) || state.chrome_profile(id) != profile {
            return Err("账号已移除或专用 Chrome 资料已变更，获取 token 已停止".into());
        }
        // Retry validation/storage with the same generated token if the network is unavailable.
        browser_credentials(id, Some(Some(&credentials)))?;
        import_account(AR, &mut state, id, &credentials.token, None)
            .await
            .map_err(|error| format!("新 token 已安全暂存，核对或保存未完成：{error}。可再次点击「获取 token」重试保存。"))?;
        if browser_credentials(id, Some(None)).is_err() {
            log::warn!("AgentRouter #{id} 浏览器换签暂存凭据清理失败");
        }
        Ok(id)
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
}

fn validate_token(token: &str) -> Result<(), String> {
    if token.is_empty() || token.len() > 2048 || !token.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("请输入官网生成的系统访问令牌".into());
    }
    Ok(())
}

async fn import_account(
    site: Site,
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
    let (name, balance) = balance(site, id, token).await?;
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
    let old = crate::services::skill_repo_tokens::wincred::read(&credential_target(site, id))
        .map_err(|e| e.to_string())?;
    #[cfg(not(windows))]
    let old: Option<String> = None;
    // Reimporting the same token must not postpone its scheduled renewal.
    let credential_changed = old.as_deref() != Some(token);
    if credential_changed {
        credential(site, id, Some(Some(token)))?;
    }
    state.accounts.insert(id, account);
    if let Some(ticket) = ticket {
        state.chrome_profiles.insert(id, ticket);
        state.pending_chrome = None;
    }
    if let Err(e) = save(site, state) {
        if credential_changed {
            credential(site, id, Some(old.as_deref()))?;
        }
        return Err(e);
    }
    if let Some(account) = state.accounts.get(&id) {
        if let Err(error) = prepare_local_route(site, account, token).await {
            log::warn!("{} #{id} 无法准备已绑定的 Key: {error}", site.label());
        }
    }
    #[cfg(windows)]
    if let Some(ticket) = ticket.filter(|_| site == AR) {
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
    site: Option<Site>,
) -> Result<i64, String> {
    main_window(&window)?;
    let site = site.unwrap_or_default();
    validate_token(token.trim())?;
    if read(site)?.pending_chrome != Some(ticket) {
        return Err("待关联的 Chrome 窗口已变更".into());
    }
    #[cfg(windows)]
    {
        let id = match id {
            Some(id) => id,
            None if site != AR => return Err("请填写个人设置页显示的用户 ID".into()),
            None => {
                let chrome = installed_chrome().ok_or("找不到 Google Chrome")?;
                tauri::async_runtime::spawn_blocking(move || {
                    chrome_login::account_id(&chrome, ticket)
                })
                .await
                .map_err(|e| e.to_string())??
            }
        };
        let _lock = ACCOUNTS_LOCK.lock().await;
        let mut state = read(site)?;
        import_account(site, &mut state, id, token.trim(), Some(ticket)).await?;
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
    site: Option<Site>,
) -> Result<Value, String> {
    main_window(&window)?;
    let site = site.unwrap_or_default();
    let _lock = ACCOUNTS_LOCK.lock().await;
    let mut state = read(site)?;
    match action {
        Action::Import { id, token } => {
            import_account(site, &mut state, id, token.trim(), None).await?;
            return Ok(Value::Null);
        }
        Action::AbandonLogin { ticket } => {
            if state.pending_chrome != Some(ticket) {
                return Err("待关联的窗口已变更".into());
            }
            state.pending_chrome = None;
            save(site, &state)?;
            #[cfg(windows)]
            if site == AR {
                clear_pending_credentials(ticket);
            }
            return Ok(Value::Null);
        }
        Action::Remove { id } => {
            let key_id = state
                .accounts
                .remove(&id)
                .and_then(|account| account.key_id);
            if state.active == Some(id) {
                state.active = None;
            }
            save(site, &state)?;
            delete_local_key(site, id, key_id);
            credential(site, id, Some(None))?;
            #[cfg(windows)]
            if site == AR {
                browser_credentials(id, Some(None))?;
            }
            return Ok(Value::Null);
        }
        Action::Unbind { id } => {
            let key_id = state
                .accounts
                .get_mut(&id)
                .ok_or("账号已移除")?
                .key_id
                .take();
            if state.active == Some(id) {
                state.active = None;
            }
            save(site, &state)?;
            delete_local_key(site, id, key_id);
            return Ok(Value::Null);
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
            let token = credential(site, id, None)?;
            match op {
                Action::Refresh { .. } => {
                    update_balance(site, account, &token).await?;
                }
                Action::Keys { .. } => {
                    let mut list = keys(site, id, &token).await?;
                    for key in &mut list {
                        key.key.clear();
                    }
                    return serde_json::to_value(list).map_err(|e| e.to_string());
                }
                Action::Reveal { key_id, .. } => {
                    let key = key_by_id(site, id, &token, key_id).await?;
                    return Ok(json!(key_secret(site, id, &token, &key).await?));
                }
                Action::Create { name, .. } => {
                    let name = name.trim();
                    if name.is_empty() || name.chars().count() > 30 {
                        return Err("Key 名称需为 1 至 30 个字符".into());
                    }
                    api(site, Method::POST, "/api/token/", Some((id,&token)), Some(json!({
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
                        site,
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
                        save(site, &state)?;
                        delete_local_key(site, id, Some(key_id));
                        return Ok(Value::Null);
                    }
                    delete_local_key(site, id, Some(key_id));
                }
                Action::Select { key_id, .. } | Action::Bind { key_id, .. } => {
                    let key = key_by_id(site, id, &token, key_id).await?;
                    if !key.usable() {
                        return Err("所选 Key 已停用或过期".into());
                    }
                    if activate && state.active != Some(id) {
                        update_balance(site, account, &token).await?;
                    }
                    let secret = key_secret(site, id, &token, &key).await?;
                    store_local_key(site, id, &key, secret)?;
                    let previous = account.key_id;
                    account.key_id = Some(key_id);
                    if activate || state.active.is_none() {
                        state.active = Some(id);
                    }
                    if let Err(error) = save(site, &state) {
                        if previous != Some(key_id) {
                            delete_local_key(site, id, Some(key_id));
                        }
                        return Err(error);
                    }
                    delete_local_key(site, id, previous.filter(|&bound| bound != key_id));
                    return Ok(Value::Null);
                }
                _ => unreachable!(),
            }
        }
    }
    save(site, &state)?;
    Ok(Value::Null)
}

#[derive(Serialize, Deserialize)]
struct LocalKey {
    secret: String,
    expired_time: i64,
}

#[cfg(windows)]
fn model_key_target(site: Site, id: i64, key_id: i64) -> String {
    format!("cc-switch-{}-model-key:{id}:{key_id}", site.slug())
}

#[cfg(windows)]
fn read_local_key(site: Site, id: i64, key_id: i64) -> Result<Option<LocalKey>, String> {
    use crate::services::skill_repo_tokens::wincred;
    wincred::read(&model_key_target(site, id, key_id))
        .map_err(|error| error.to_string())?
        .map(|value| {
            serde_json::from_str(&value).map_err(|_| "本地 Key 无法读取，请重新绑定".into())
        })
        .transpose()
}

#[cfg(not(windows))]
fn read_local_key(_: Site, _: i64, _: i64) -> Result<Option<LocalKey>, String> {
    Ok(None)
}

#[cfg(windows)]
fn store_local_key(site: Site, id: i64, key: &Key, secret: String) -> Result<AccountRoute, String> {
    use crate::services::skill_repo_tokens::wincred;
    if !key.usable() {
        return Err("已绑定的 Key 已停用或过期，请在授权中心重新绑定".into());
    }
    let stored = LocalKey {
        secret,
        expired_time: key.expired_time,
    };
    let value = serde_json::to_string(&stored).map_err(|_| "无法保存本地 Key")?;
    wincred::write(&model_key_target(site, id, key.id), &id.to_string(), &value)
        .map_err(|error| error.to_string())?;
    Ok(AccountRoute {
        site,
        account_id: id,
        key: stored.secret,
    })
}

#[cfg(not(windows))]
fn store_local_key(_: Site, _: i64, _: &Key, _: String) -> Result<AccountRoute, String> {
    Err("此版本的账号管理需要 Windows".into())
}

fn delete_local_key(_site: Site, _id: i64, _key_id: Option<i64>) {
    #[cfg(windows)]
    if let Some(key_id) = _key_id {
        if let Err(error) = crate::services::skill_repo_tokens::wincred::delete(&model_key_target(
            _site, _id, key_id,
        )) {
            log::warn!("{} #{} 的本地 Key 清理失败: {error}", _site.label(), _id);
        }
    }
}

fn local_route(site: Site, account: &Account) -> Result<Option<AccountRoute>, String> {
    let Some(key_id) = account.key_id else {
        return Ok(None);
    };
    let Some(stored) = read_local_key(site, account.id, key_id)? else {
        return Ok(None);
    };
    if stored.expired_time != -1 && stored.expired_time <= chrono::Utc::now().timestamp() {
        return Err("已绑定的 Key 已过期，请在授权中心重新绑定".into());
    }
    Ok(Some(AccountRoute {
        site,
        account_id: account.id,
        key: stored.secret,
    }))
}

fn active_account(state: &Accounts) -> Option<&Account> {
    state
        .active
        .and_then(|id| state.accounts.get(&id))
        .filter(|account| account.key_id.is_some())
}

async fn prepare_local_route(
    site: Site,
    account: &Account,
    token: &str,
) -> Result<Option<AccountRoute>, String> {
    match (local_route(site, account)?, account.key_id) {
        (None, Some(key_id)) => {
            let key = key_by_id(site, account.id, token, key_id).await?;
            let secret = key_secret(site, account.id, token, &key).await?;
            store_local_key(site, account.id, &key, secret).map(Some)
        }
        (route, _) => Ok(route),
    }
}

async fn update_balance(site: Site, account: &mut Account, token: &str) -> Result<(), String> {
    (account.name, account.balance) = balance(site, account.id, token).await?;
    account.updated = chrono::Utc::now().timestamp();
    Ok(())
}

pub(crate) async fn switch_after_quota(
    site: Site,
    tried: &HashSet<i64>,
) -> Result<Option<AccountRoute>, String> {
    let _lock = ACCOUNTS_LOCK.lock().await;
    let mut state = read(site)?;
    // Another request or a manual switch may already have picked a usable route.
    if let Some(active) = active_account(&state) {
        if !tried.contains(&active.id) {
            if let Ok(Some(route)) = local_route(site, active) {
                return Ok(Some(route));
            }
        }
    }
    let mut selected = None;
    for account in state.accounts.values_mut() {
        if tried.contains(&account.id) || account.key_id.is_none() {
            continue;
        }
        match load_candidate(site, account).await {
            Ok(Some(route)) => {
                selected = Some(route);
                break;
            }
            Ok(None) => {}
            Err(error) => log::warn!("{} #{} 无法接替请求: {error}", site.label(), account.id),
        }
    }
    if let Some(route) = &selected {
        state.active = Some(route.account_id);
    }
    save(site, &state)?;
    Ok(selected)
}

async fn load_candidate(site: Site, account: &mut Account) -> Result<Option<AccountRoute>, String> {
    let token = credential(site, account.id, None)?;
    update_balance(site, account, &token).await?;
    if account.balance <= 0. {
        return Ok(None);
    }
    prepare_local_route(site, account, &token).await
}

#[cfg(windows)]
fn selected_account(state: &Accounts) -> Option<&Account> {
    active_account(state).or_else(|| {
        state
            .accounts
            .values()
            .find(|account| account.key_id.is_some())
    })
}

#[cfg(windows)]
pub(crate) async fn prepare_active_key() {
    let _lock = ACCOUNTS_LOCK.lock().await;
    for site in Site::ALL {
        let result = async {
            let state = read(site)?;
            if let Some(account) = selected_account(&state) {
                if local_route(site, account)?.is_none() {
                    let token = credential(site, account.id, None)?;
                    prepare_local_route(site, account, &token).await?;
                }
            }
            Ok::<(), String>(())
        }
        .await;
        if let Err(error) = result {
            log::warn!("{} 无法准备已绑定的 Key: {error}", site.label());
        }
    }
}

pub async fn resolve(site: Site, url: &str) -> Result<String, String> {
    Ok(resolve_account(site, url).await?.key)
}

pub(crate) async fn resolve_account(site: Site, url: &str) -> Result<AccountRoute, String> {
    let label = site.label();
    if !site.owns(url) {
        return Err(format!("{label} 绑定仅可用于官网 HTTPS 地址"));
    }
    if let Some(account) = active_account(&read(site)?) {
        if let Ok(Some(route)) = local_route(site, account) {
            return Ok(route);
        }
    }
    // Re-read if a concurrent rebind or an upgrade is preparing the local key.
    let _lock = ACCOUNTS_LOCK.lock().await;
    let mut state = read(site)?;
    if let Some(account) = active_account(&state) {
        return local_route(site, account)?.ok_or_else(|| {
            format!(
                "{label} #{} 的本地 Key 尚未准备好，请在授权中心重新绑定 Key。",
                account.id
            )
        });
    }
    let route = state
        .accounts
        .values()
        .find_map(|account| local_route(site, account).ok().flatten())
        .ok_or_else(|| format!("请在授权中心为至少一个 {label} 账号绑定 Key"))?;
    state.active = Some(route.account_id);
    save(site, &state)?;
    Ok(route)
}
