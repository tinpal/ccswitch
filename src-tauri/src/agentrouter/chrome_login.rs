use super::LoginProvider;
use std::{
    ffi::OsString,
    fs,
    path::PathBuf,
    process::Command,
    thread,
    time::{Duration, Instant},
};
use windows::{
    core::Result as WinResult,
    Win32::{
        Foundation::HWND,
        System::{
            Com::{
                CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
                COINIT_MULTITHREADED,
            },
            Variant::VARIANT,
        },
        UI::{
            Accessibility::*,
            WindowsAndMessaging::{GetClassNameW, GetForegroundWindow},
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
                        "Chrome 管理策略指定了统一数据目录，无法隔离账号，本次未打开领取窗口。"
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
pub(super) fn open(
    chrome: PathBuf,
    account_id: i64,
    provider: LoginProvider,
) -> Result<(), String> {
    check_profile_policy()?;
    let profile_dir = super::local_dir()?
        .join("chrome-profiles")
        .join(account_id.to_string());
    fs::create_dir_all(&profile_dir).map_err(|e| format!("创建账号专用 Chrome 目录失败：{e}"))?;
    let mut data_arg = OsString::from("--user-data-dir=");
    data_arg.push(&profile_dir);
    let url = format!(
        "https://agentrouter.org/login?ccswitch_login={}",
        uuid::Uuid::new_v4()
    );
    Command::new(chrome)
        .arg(data_arg)
        .args([
            "--no-first-run",
            "--no-default-browser-check",
            "--force-renderer-accessibility",
            "--new-window",
        ])
        .arg(&url)
        .spawn()
        .map_err(|e| format!("打开账号专用 Chrome 失败：{e}"))?;
    // SAFETY: All COM objects are created, used and dropped on this same blocking thread.
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
        .ok()
        .map_err(|e| format!("Chrome 已打开，请在官网选择登录方式（{e}）"))?;
    let result = choose_provider(&url, provider);
    unsafe { CoUninitialize() };
    result
}

fn choose_provider(url: &str, provider: LoginProvider) -> Result<(), String> {
    let automation: IUIAutomation =
        unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
            .map_err(|_| "Chrome 已打开，请在官网选择登录方式")?;
    let timeout = Instant::now() + Duration::from_secs(25);
    while Instant::now() < timeout {
        let hwnd = unsafe { GetForegroundWindow() };
        let mut class_name = [0; 80];
        let len = unsafe { GetClassNameW(hwnd, &mut class_name) };
        if len > 0
            && class_name[..len as usize]
                .iter()
                .copied()
                .eq("Chrome_WidgetWin_1".encode_utf16())
        {
            if let Ok(Some(button)) = login_button(&automation, hwnd, url, provider) {
                // Invoke at most once even if the accessibility provider fails mid-navigation.
                return unsafe { button.Invoke() }
                    .map_err(|_| "Chrome 已打开，请在官网确认登录方式".to_owned());
            }
        }
        thread::sleep(Duration::from_millis(350));
    }
    Err("Chrome 已打开，但未找到本次登录页的入口。若已进入控制台，请按官网提示重新登录；若仍在登录页，可直接选择登录方式。".into())
}

fn control_type(
    automation: &IUIAutomation,
    id: UIA_CONTROLTYPE_ID,
) -> WinResult<IUIAutomationCondition> {
    unsafe { automation.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(id.0)) }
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

fn login_button(
    automation: &IUIAutomation,
    hwnd: HWND,
    url: &str,
    provider: LoginProvider,
) -> WinResult<Option<IUIAutomationInvokePattern>> {
    let names = match provider {
        LoginProvider::Github => ["使用GitHub继续", "ContinuewithGitHub"],
        LoginProvider::Linuxdo => ["使用LinuxDO继续", "ContinuewithLinuxDO"],
    };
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
            let normalized: String = label.chars().filter(|c| !c.is_whitespace()).collect();
            if !names.iter().any(|n| n.eq_ignore_ascii_case(&normalized))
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
