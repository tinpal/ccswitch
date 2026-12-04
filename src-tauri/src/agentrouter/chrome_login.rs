use super::{LoginProvider, Site, AR};
#[path = "chrome_connect.rs"]
mod connect;
pub(super) use connect::{connect_new_account, refresh_account_token, verify_pending_account};
use std::{
    ffi::OsString,
    fs,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};
use windows::{
    core::{w, Result as WinResult, BOOL, PCWSTR},
    Win32::{
        Foundation::{HWND, LPARAM, POINT},
        System::{
            Com::{
                CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
                COINIT_MULTITHREADED,
            },
            Variant::VARIANT,
        },
        UI::{
            Accessibility::*,
            WindowsAndMessaging::{
                EnumWindows, FindWindowExW, GetClassNameW, GetForegroundWindow,
                GetWindowThreadProcessId, IsWindow, IsWindowVisible, SetCursorPos, HWND_MESSAGE,
            },
        },
    },
};

// Chrome gives a mandatory UserDataDir policy precedence over the command line.
fn check_profile_policy() -> Result<(), String> {
    use winreg::{
        enums::{
            HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY,
        },
        RegKey,
    };
    for hive in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
            let policy = RegKey::predef(hive)
                .open_subkey_with_flags(r"Software\Policies\Google\Chrome", KEY_READ | view)
                .and_then(|key| key.get_raw_value("UserDataDir"));
            match policy {
                Ok(_) => {
                    return Err(
                        "Chrome 管理策略指定了统一数据目录，无法隔离账号，本次未打开账号窗口。"
                            .into(),
                    )
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("无法核对 Chrome 账号目录策略：{e}")),
            }
        }
    }
    Ok(())
}

// Only the foreground document for this one user-initiated navigation is eligible.
// No callbacks, cookies, browser debugging ports or third-party pages are used.
fn launch(chrome: &Path, site: Site, profile: &str, url: &str) -> Result<(), String> {
    check_profile_policy()?;
    let profile_dir = profile_dir(site, profile)?;
    fs::create_dir_all(&profile_dir).map_err(|e| format!("创建账号专用 Chrome 目录失败：{e}"))?;
    let mut data_arg = OsString::from("--user-data-dir=");
    data_arg.push(&profile_dir);
    Command::new(chrome)
        .arg(data_arg)
        .args([
            "--no-first-run",
            "--no-default-browser-check",
            "--force-renderer-accessibility",
            "--new-window",
        ])
        .arg(url)
        .spawn()
        .map_err(|e| format!("打开账号专用 Chrome 失败：{e}"))?;
    Ok(())
}

fn profile_dir(site: Site, profile: &str) -> Result<PathBuf, String> {
    Ok(super::local_dir(site)?
        .join("chrome-profiles")
        .join(profile))
}

pub(super) fn open_personal(chrome: &Path, site: Site, profile: &str) -> Result<(), String> {
    launch(
        chrome,
        site,
        profile,
        &format!("{}/console/personal", site.origin()),
    )
}

pub(super) fn open(chrome: PathBuf, profile: &str, provider: LoginProvider) -> Result<(), String> {
    let url = format!(
        "https://agentrouter.org/login?ccswitch_login={}",
        uuid::Uuid::new_v4()
    );
    let previous_windows = top_level_windows().ok();
    let profile_dir = profile_dir(AR, profile)?;
    launch(&chrome, AR, profile, &url)?;
    with_automation(|automation| {
        choose_provider(
            automation,
            &url,
            provider,
            &profile_dir,
            previous_windows.as_deref(),
        )
    })
}

fn with_automation<T>(work: impl FnOnce(&IUIAutomation) -> Result<T, String>) -> Result<T, String> {
    // SAFETY: All COM objects are created, used and dropped on this same blocking thread.
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
        .ok()
        .map_err(|e| format!("Chrome 已打开，辅助功能不可用（{e}）"))?;
    let result =
        unsafe { CoCreateInstance::<_, IUIAutomation>(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
            .map_err(|_| "Chrome 已打开，无法访问该窗口".to_owned())
            .and_then(|automation| work(&automation));
    unsafe { CoUninitialize() };
    result
}

fn foreground_chrome() -> Option<HWND> {
    let hwnd = unsafe { GetForegroundWindow() };
    is_chrome_window(hwnd).then_some(hwnd)
}

fn is_chrome_window(hwnd: HWND) -> bool {
    let mut class_name = [0; 80];
    let len = unsafe { GetClassNameW(hwnd, &mut class_name) };
    len > 0
        && class_name[..len as usize]
            .iter()
            .copied()
            .eq("Chrome_WidgetWin_1".encode_utf16())
}

fn top_level_windows() -> WinResult<Vec<HWND>> {
    unsafe extern "system" fn collect(hwnd: HWND, param: LPARAM) -> BOOL {
        // EnumWindows calls synchronously with the list borrowed below.
        unsafe {
            (&mut *(param.0 as *mut Vec<HWND>)).push(hwnd);
        }
        true.into()
    }
    let mut windows = Vec::new();
    unsafe {
        EnumWindows(
            Some(collect),
            LPARAM((&mut windows as *mut Vec<HWND>) as isize),
        )?;
    }
    Ok(windows)
}

fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    pid
}

// Chrome's Windows ProcessSingleton owns a message-only window named after the
// user data directory. It identifies browsers which predate our launch, too.
fn profile_pid(dir: &Path) -> Option<u32> {
    let title: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    let owner = unsafe {
        FindWindowExW(
            Some(HWND_MESSAGE),
            None,
            w!("Chrome_MessageWindow"),
            PCWSTR(title.as_ptr()),
        )
    }
    .ok()?;
    Some(window_pid(owner)).filter(|pid| *pid != 0)
}

struct LogoutTab {
    hwnd: HWND,
    pid: u32,
    tab: IUIAutomationElement,
}

fn selected_browser_tab(
    automation: &IUIAutomation,
    window: &IUIAutomationElement,
) -> Option<IUIAutomationElement> {
    unsafe {
        let candidates = window
            .FindAll(
                TreeScope_Descendants,
                &control_type(automation, UIA_TabItemControlTypeId).ok()?,
            )
            .ok()?;
        let walker = automation.ControlViewWalker().ok()?;
        for i in 0..candidates.Length().ok()? {
            let tab = candidates.GetElement(i).ok()?;
            let selected = tab
                .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(
                    UIA_SelectionItemPatternId,
                )
                .and_then(|pattern| pattern.CurrentIsSelected())
                .is_ok_and(|v| v.as_bool());
            if !selected {
                continue;
            }
            // Both the tab strip and an ARIA tab in the site's dashboard can be
            // selected simultaneously. Only accept an ancestor chain outside the document.
            let mut parent = walker.GetParentElement(&tab).ok()?;
            loop {
                if automation.CompareElements(window, &parent).ok()?.as_bool() {
                    return Some(tab);
                }
                if parent.CurrentControlType().ok()? == UIA_DocumentControlTypeId {
                    break;
                }
                parent = walker.GetParentElement(&parent).ok()?;
            }
        }
        None
    }
}

impl LogoutTab {
    fn capture(
        automation: &IUIAutomation,
        hwnd: HWND,
        dir: &Path,
        previous: &[HWND],
        marked_url: &str,
    ) -> Option<Self> {
        if previous.contains(&hwnd) {
            return None;
        }
        let pid = profile_pid(dir)?;
        if window_pid(hwnd) != pid {
            return None;
        }
        unsafe {
            let window = automation.ElementFromHandle(hwnd).ok()?;
            let doc = window
                .FindFirst(
                    TreeScope_Descendants,
                    &control_type(automation, UIA_DocumentControlTypeId).ok()?,
                )
                .ok()?;
            let address = value(&doc)?;
            if address != marked_url && !is_agentrouter_console(&address) {
                return None;
            }
            // --new-window should create a single new browser window for this
            // profile. If two appear together, do not guess which one to follow.
            let count = top_level_windows()
                .ok()?
                .iter()
                .filter(|h| {
                    !previous.contains(h)
                        && window_pid(**h) == pid
                        && IsWindowVisible(**h).as_bool()
                        && is_chrome_window(**h)
                })
                .count();
            if count != 1 {
                return None;
            }
            let tab = selected_browser_tab(automation, &window)?;
            Some(Self { hwnd, pid, tab })
        }
    }

    fn selected(&self, automation: &IUIAutomation, hwnd: HWND) -> bool {
        if hwnd != self.hwnd || window_pid(hwnd) != self.pid {
            return false;
        }
        unsafe {
            automation
                .ElementFromHandle(hwnd)
                .ok()
                .and_then(|window| selected_browser_tab(automation, &window))
                .is_some_and(|current| {
                    automation
                        .CompareElements(&self.tab, &current)
                        .is_ok_and(|v| v.as_bool())
                })
        }
    }
}

fn is_agentrouter_console(address: &str) -> bool {
    url::Url::parse(address).is_ok_and(|u| {
        AR.owns(address) && (u.path() == "/console" || u.path().starts_with("/console/"))
    })
}

fn choose_provider(
    automation: &IUIAutomation,
    url: &str,
    provider: LoginProvider,
    dir: &Path,
    previous_windows: Option<&[HWND]>,
) -> Result<(), String> {
    const LOGGED_OUT: &str = "https://agentrouter.org/login";
    let mut timeout = Instant::now() + Duration::from_secs(25);
    let mut bound: Option<LogoutTab> = None;
    let mut account_menu_opened = false;
    let mut logout_invoked = false;
    while Instant::now() < timeout {
        if bound
            .as_ref()
            .is_some_and(|t| !unsafe { IsWindow(Some(t.hwnd)) }.as_bool())
        {
            return Err("本次领取打开的 Chrome 窗口已关闭".into());
        }
        if let Some(hwnd) = foreground_chrome() {
            if bound.is_none() {
                bound = previous_windows
                    .and_then(|before| LogoutTab::capture(automation, hwnd, dir, before, url));
                if bound.is_some() {
                    timeout = Instant::now() + Duration::from_secs(120);
                }
            }
            if let Some(tab) = &bound {
                if tab.selected(automation, hwnd) && !logout_invoked {
                    if let Some((action, action_kind)) =
                        // Navigation can invalidate an accessibility snapshot.
                        // Retry with a fresh document instead of failing the login.
                        logout_action(automation, hwnd, url, !account_menu_opened)
                                .ok()
                                .flatten()
                    {
                        if tab.selected(automation, hwnd)
                            && unsafe { GetForegroundWindow() } == hwnd
                        {
                            // The site's handler calls /api/user/logout with this
                            // browser session and clears its React/localStorage state.
                            match action_kind {
                                LogoutAction::Logout => logout_invoked = true,
                                LogoutAction::OpenAccountMenu => account_menu_opened = true,
                                LogoutAction::DismissAnnouncement => account_menu_opened = false,
                            }
                            action
                                .invoke()
                                .map_err(|e| format!("自动退出操作失败：{e}"))?;
                            continue;
                        }
                    }
                }
            }
            let button = match &bound {
                Some(tab) if tab.selected(automation, hwnd) => {
                    login_button(automation, hwnd, url, provider)
                        .ok()
                        .flatten()
                        .or_else(|| {
                            login_button(automation, hwnd, LOGGED_OUT, provider)
                                .ok()
                                .flatten()
                        })
                        .filter(|_| {
                            tab.selected(automation, hwnd)
                                && unsafe { GetForegroundWindow() } == hwnd
                        })
                }
                Some(_) => None,
                None => login_button(automation, hwnd, url, provider).ok().flatten(),
            };
            if let Some(button) = button {
                // Invoke at most once even if the accessibility provider fails mid-navigation.
                return unsafe { button.Invoke() }
                    .map_err(|_| "Chrome 已打开，请在官网确认登录方式".to_owned());
            }
        }
        thread::sleep(Duration::from_millis(350));
    }
    Err("本次登录等待已结束。在 Chrome 登录页可直接选择登录方式。".into())
}

// The header account menu names its trigger with the avatar initial followed by
// the username. Never guess an arbitrary button from its position in the page.
fn matches_account_menu(label: &str) -> bool {
    let label = label
        .trim()
        .strip_suffix("chevron_down")
        .unwrap_or(label)
        .trim();
    let compact: String = label.chars().filter(|c| !c.is_whitespace()).collect();
    let mut chars = compact.chars();
    let Some(initial) = chars.next() else {
        return false;
    };
    let username = chars.as_str();
    username.chars().next().is_some_and(|first| {
        initial.to_uppercase().to_string() == first.to_uppercase().to_string()
            && username
                .chars()
                .all(|c| c.is_alphanumeric() || c == '_' || c == '-')
    })
}

fn matches_logout_menu(label: &str) -> bool {
    let label = label.trim();
    let caption = label.strip_prefix("exit ").unwrap_or(label).trim();
    matches!(
        caption,
        "退出" | "退出登录" | "注销" | "Logout" | "Log out" | "Sign out"
    )
}

// The site's account dropdown opens on hover. Invoke/Expand on its trigger
// does not dispatch the mouse-enter event required to reveal the logout item.
enum SiteAction {
    Invoke(IUIAutomationInvokePattern),
    Hover(POINT),
    Legacy(IUIAutomationLegacyIAccessiblePattern),
    Select(IUIAutomationSelectionItemPattern),
    Scroll(IUIAutomationScrollItemPattern),
}

impl SiteAction {
    fn from_element(element: &IUIAutomationElement, hover: bool) -> Option<Self> {
        unsafe {
            if hover {
                let mut point = POINT::default();
                return element
                    .GetClickablePoint(&mut point)
                    .ok()
                    .filter(|available| available.as_bool())
                    .map(|_| Self::Hover(point));
            }
            if let Ok(pattern) = element.GetCurrentPatternAs(UIA_InvokePatternId) {
                return Some(Self::Invoke(pattern));
            }
            element
                .GetCurrentPatternAs(UIA_LegacyIAccessiblePatternId)
                .ok()
                .map(Self::Legacy)
        }
    }

    fn invoke(&self) -> WinResult<()> {
        unsafe {
            match self {
                Self::Invoke(pattern) => pattern.Invoke(),
                Self::Hover(point) => SetCursorPos(point.x, point.y),
                Self::Legacy(pattern) => pattern.DoDefaultAction(),
                Self::Select(pattern) => pattern.Select(),
                Self::Scroll(pattern) => pattern.ScrollIntoView(),
            }
        }
    }
}

enum LogoutAction {
    DismissAnnouncement,
    OpenAccountMenu,
    Logout,
}

fn logout_action(
    automation: &IUIAutomation,
    hwnd: HWND,
    marked_url: &str,
    open_menu: bool,
) -> WinResult<Option<(SiteAction, LogoutAction)>> {
    unsafe {
        let window = automation.ElementFromHandle(hwnd)?;
        let doc = window.FindFirst(
            TreeScope_Descendants,
            &control_type(automation, UIA_DocumentControlTypeId)?,
        )?;
        let Some(address) = value(&doc) else {
            return Ok(None);
        };
        if address != marked_url && !is_agentrouter_console(&address) {
            return Ok(None);
        }
        let controls = doc.FindAll(TreeScope_Descendants, &automation.CreateTrueCondition()?)?;
        let walker = automation.ControlViewWalker()?;
        let mut menu = None;
        let mut menu_count = 0;
        for i in 0..controls.Length()? {
            let element = controls.GetElement(i)?;
            let kind = element.CurrentControlType()?;
            if kind != UIA_ButtonControlTypeId && kind != UIA_MenuItemControlTypeId {
                continue;
            }
            let label = element.CurrentName()?.to_string();
            let is_logout = matches_logout_menu(&label);
            let dismiss_announcement = kind == UIA_ButtonControlTypeId
                && matches!(
                    label.trim(),
                    "关闭公告" | "Close announcement" | "Close Announcement"
                );
            if !is_logout
                && !dismiss_announcement
                && !(open_menu && kind == UIA_ButtonControlTypeId && matches_account_menu(&label))
            {
                continue;
            }
            if !element.CurrentIsEnabled()?.as_bool() || element.CurrentIsOffscreen()?.as_bool() {
                continue;
            }
            let mut parent = walker.GetParentElement(&element)?;
            while parent.CurrentControlType()? != UIA_DocumentControlTypeId {
                parent = walker.GetParentElement(&parent)?;
            }
            if !automation.CompareElements(&doc, &parent)?.as_bool() {
                continue;
            }
            let Some(action) =
                SiteAction::from_element(&element, !is_logout && !dismiss_announcement)
            else {
                continue;
            };
            if GetForegroundWindow() != hwnd || value(&doc).as_deref() != Some(address.as_str()) {
                return Ok(None);
            }
            if is_logout {
                return Ok(Some((action, LogoutAction::Logout)));
            }
            if dismiss_announcement {
                return Ok(Some((action, LogoutAction::DismissAnnouncement)));
            }
            // Multiple matching triggers are ambiguous; only accept a unique one.
            menu_count += 1;
            menu = Some((action, LogoutAction::OpenAccountMenu));
        }
        Ok(if menu_count == 1 { menu } else { None })
    }
}

fn control_type(
    automation: &IUIAutomation,
    id: UIA_CONTROLTYPE_ID,
) -> WinResult<IUIAutomationCondition> {
    unsafe { automation.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(id.0)) }
}

// Read only the public account ID label in a freshly navigated personal page.
pub(super) fn account_id(chrome: &Path, ticket: uuid::Uuid) -> Result<i64, String> {
    let url = format!(
        "https://agentrouter.org/console/personal?ccswitch_connect={}",
        uuid::Uuid::new_v4()
    );
    launch(chrome, AR, &ticket.to_string(), &url)?;
    with_automation(|automation| {
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            if let Some(hwnd) = foreground_chrome() {
                if let Ok(Some(id)) = personal_page_id(automation, hwnd, &url) {
                    return Ok(id);
                }
            }
            thread::sleep(Duration::from_millis(350));
        }
        Err("未识别到个人设置页的 ID。请回到 CC Switch 填入该窗口显示的用户 ID 后重试。".into())
    })
}

fn personal_page_id(automation: &IUIAutomation, hwnd: HWND, url: &str) -> WinResult<Option<i64>> {
    unsafe {
        let window = automation.ElementFromHandle(hwnd)?;
        let doc = window.FindFirst(
            TreeScope_Descendants,
            &control_type(automation, UIA_DocumentControlTypeId)?,
        )?;
        if !at_login_url(automation, &window, &doc, url)? {
            return Ok(None);
        }
        let found = connect::document_account_id(automation, &doc)?;
        if GetForegroundWindow() != hwnd || !at_login_url(automation, &window, &doc, url)? {
            return Ok(None);
        }
        Ok(found)
    }
}

fn value(element: &IUIAutomationElement) -> Option<String> {
    unsafe {
        element
            .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
            .and_then(|p| p.CurrentValue())
            .ok()
            .filter(|s| !s.is_empty())
            .or_else(|| {
                element
                    .GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(
                        UIA_LegacyIAccessiblePatternId,
                    )
                    .and_then(|p| p.CurrentValue())
                    .ok()
            })
            .map(|s| s.to_string())
    }
}

fn at_login_url(
    automation: &IUIAutomation,
    window: &IUIAutomationElement,
    doc: &IUIAutomationElement,
    url: &str,
) -> WinResult<bool> {
    if let Some(location) =
        value(doc).filter(|s| s.starts_with("https://") || s.starts_with("http://"))
    {
        return Ok(location == url);
    }
    if url == "https://agentrouter.org/login" {
        // A bare URL has no per-launch marker. Require a verified HTTPS document
        // in addition to the profile, window and tab checks in choose_provider.
        return Ok(false);
    }
    // Some Chrome versions expose the URL only in the browser toolbar. Match the
    // nonce as well as the origin/path. Never use a page-supplied address field.
    unsafe {
        let toolbar = window.FindFirst(
            TreeScope_Descendants,
            &control_type(automation, UIA_ToolBarControlTypeId)?,
        )?;
        let address = toolbar.FindFirst(
            TreeScope_Descendants,
            &control_type(automation, UIA_EditControlTypeId)?,
        )?;
        Ok(value(&address)
            .is_some_and(|v| v == url || Some(v.as_str()) == url.strip_prefix("https://")))
    }
}

fn matches_provider_button(provider: LoginProvider, label: &str) -> bool {
    let label: String = label.chars().filter(|c| !c.is_whitespace()).collect();
    // Chrome may include the site's GitHub icon alt text in the button name.
    let (caption, names) = match provider {
        LoginProvider::Github => (
            label.strip_prefix("github_logo").unwrap_or(&label),
            ["使用GitHub继续", "ContinuewithGitHub"],
        ),
        LoginProvider::Linuxdo => (label.as_str(), ["使用LinuxDO继续", "ContinuewithLinuxDO"]),
    };
    names.iter().any(|name| name.eq_ignore_ascii_case(caption))
}

fn login_button(
    automation: &IUIAutomation,
    hwnd: HWND,
    url: &str,
    provider: LoginProvider,
) -> WinResult<Option<IUIAutomationInvokePattern>> {
    unsafe {
        let window = automation.ElementFromHandle(hwnd)?;
        let doc = window.FindFirst(
            TreeScope_Descendants,
            &control_type(automation, UIA_DocumentControlTypeId)?,
        )?;
        if !at_login_url(automation, &window, &doc, url)? {
            return Ok(None);
        }
        let buttons = doc.FindAll(
            TreeScope_Descendants,
            &control_type(automation, UIA_ButtonControlTypeId)?,
        )?;
        for index in 0..buttons.Length()? {
            let button = buttons.GetElement(index)?;
            let label = button.CurrentName()?.to_string();
            if !matches_provider_button(provider, &label)
                || !button.CurrentIsEnabled()?.as_bool()
                || button.CurrentIsOffscreen()?.as_bool()
            {
                continue;
            }
            // Reject controls inside subframes. Only the site's own document may
            // supply the provider selector, even while a consent frame is visible.
            let walker = automation.ControlViewWalker()?;
            let mut parent = walker.GetParentElement(&button)?;
            while parent.CurrentControlType()? != UIA_DocumentControlTypeId {
                parent = walker.GetParentElement(&parent)?;
            }
            if automation.CompareElements(&doc, &parent)?.as_bool()
                && GetForegroundWindow() == hwnd
                && at_login_url(automation, &window, &doc, url)?
            {
                return button.GetCurrentPatternAs(UIA_InvokePatternId).map(Some);
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_menu_requires_avatar_initial_and_username() {
        for label in [
            "A alice",
            "G github_test",
            "L linuxdo-42",
            "L linuxdo_743023 chevron_down",
            "张 张三",
        ] {
            assert!(matches_account_menu(label), "{label}");
        }
        for label in [
            "",
            "A",
            "登录",
            "退出",
            "使用 GitHub 继续",
            "钱包",
            "A bob",
            "A alice@example.org",
        ] {
            assert!(!matches_account_menu(label), "{label}");
        }
    }
    #[test]
    fn logout_menu_accepts_chrome_icon_alt_text() {
        for label in ["退出", "exit 退出", "exit Log out", "Sign out"] {
            assert!(matches_logout_menu(label), "{label}");
        }
        for label in [
            "退出所有账号",
            "exit 删除账号",
            "关闭",
            "user_setting 个人设置",
        ] {
            assert!(!matches_logout_menu(label), "{label}");
        }
    }
}
