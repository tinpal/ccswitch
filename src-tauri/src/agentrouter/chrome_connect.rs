use super::super::{LoginProvider, NewCredentials};
use super::{
    control_type, foreground_chrome, is_agentrouter_console, launch, login_button,
    selected_browser_tab, top_level_windows, value, window_pid, with_automation, LogoutTab,
    SiteAction,
};
use std::{
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};
use windows::{
    core::Result as WinResult,
    Win32::UI::{
        Accessibility::*,
        WindowsAndMessaging::{GetForegroundWindow, IsWindow},
    },
    Win32::{Foundation::HWND, System::Variant::VARIANT},
};

const PERSONAL: &str = "https://agentrouter.org/console/personal";

struct ConnectionWindow {
    hwnd: HWND,
    pid: u32,
}

impl ConnectionWindow {
    fn capture(
        automation: &IUIAutomation,
        hwnd: HWND,
        dir: &std::path::Path,
        previous: &[HWND],
        marked_url: &str,
    ) -> Option<Self> {
        // Reuse the verified launch/profile checks, but retain only the window.
        // New-account login can finish in either the original or another tab.
        let original = LogoutTab::capture(automation, hwnd, dir, previous, marked_url)?;
        Some(Self {
            hwnd: original.hwnd,
            pid: original.pid,
        })
    }

    fn owns(&self, hwnd: HWND, pid: u32) -> bool {
        hwnd == self.hwnd && pid == self.pid
    }

    fn selected_console_tab<T>(
        &self,
        hwnd: HWND,
        pid: u32,
        address: &str,
        selected: Option<T>,
    ) -> Option<T> {
        if self.owns(hwnd, pid) && is_agentrouter_console(address) {
            selected
        } else {
            None
        }
    }
}

struct ConnectionPage {
    tab: IUIAutomationElement,
    doc: IUIAutomationElement,
    address: String,
}

impl ConnectionPage {
    fn fresh(&self, automation: &IUIAutomation, window: &ConnectionWindow) -> bool {
        if unsafe { GetForegroundWindow() } != window.hwnd {
            return false;
        }
        console_page(automation, window, window.hwnd)
            .ok()
            .flatten()
            .is_some_and(|current| unsafe {
                current.address == self.address
                    && automation
                        .CompareElements(&self.tab, &current.tab)
                        .is_ok_and(|value| value.as_bool())
                    && automation
                        .CompareElements(&self.doc, &current.doc)
                        .is_ok_and(|value| value.as_bool())
            })
    }
}

fn verify_generated_account(generated_for: Option<i64>, id: i64) -> Result<(), String> {
    if generated_for.is_some_and(|generated_id| generated_id != id) {
        return Err("生成令牌后登录账号发生变化，自动关联已停止，请回到原账号重试。".into());
    }
    Ok(())
}

fn verify_expected_account(expected: Option<i64>, actual: i64) -> Result<(), String> {
    if expected.is_some_and(|id| id != actual) {
        return Err("Chrome 登录的账号与所选账号不匹配，请登录所选账号后重试获取 token。".into());
    }
    Ok(())
}

fn can_read_token(expected: Option<i64>, generated_for: Option<i64>) -> bool {
    expected.is_none() || generated_for == expected
}

fn generation_captions(expected: Option<i64>) -> &'static [&'static str] {
    if expected.is_some() {
        &[
            "生成令牌",
            "Generate Token",
            "重新生成令牌",
            "Regenerate Token",
        ]
    } else {
        &["生成令牌", "Generate Token"]
    }
}

pub(crate) fn verify_pending_account(
    ticket: uuid::Uuid,
    pending: Option<uuid::Uuid>,
    already_imported: bool,
) -> Result<(), String> {
    if pending != Some(ticket) {
        return Err("自动关联已取消或登录窗口已变更".into());
    }
    if already_imported {
        return Err(
            "此账号已导入，请在 Chrome 登录账号列表中选择它。自动生成已停止，现有令牌未被替换。"
                .into(),
        );
    }
    Ok(())
}

pub(crate) fn connect_new_account(
    chrome: PathBuf,
    ticket: uuid::Uuid,
    check: impl Fn(Option<i64>) -> Result<(), String>,
) -> Result<NewCredentials, String> {
    connect_account(chrome, ticket.to_string(), None, None, check)
}

pub(crate) fn refresh_account_token(
    chrome: PathBuf,
    profile: String,
    id: i64,
    login: LoginProvider,
    check: impl Fn(Option<i64>) -> Result<(), String>,
) -> Result<NewCredentials, String> {
    connect_account(chrome, profile, Some(id), Some(login), check)
}

fn connect_account(
    chrome: PathBuf,
    profile: String,
    expected: Option<i64>,
    login: Option<LoginProvider>,
    check: impl Fn(Option<i64>) -> Result<(), String>,
) -> Result<NewCredentials, String> {
    check(None)?;
    let marked_url = format!("{PERSONAL}?ccswitch_connect={}", uuid::Uuid::new_v4());
    let before = top_level_windows().map_err(|_| "无法识别本次登录窗口")?;
    let dir = super::profile_dir(super::super::AR, &profile)?;
    launch(&chrome, super::super::AR, &profile, &marked_url)?;
    with_automation(|automation| {
        let mut deadline = Instant::now() + Duration::from_secs(300);
        let mut bound: Option<ConnectionWindow> = None;
        let mut generated_for = None;
        let mut previous_token = None;
        let mut login_invoked = false;
        while Instant::now() < deadline {
            check(None)?;
            if bound
                .as_ref()
                .is_some_and(|tab| !unsafe { IsWindow(Some(tab.hwnd)) }.as_bool())
            {
                return Err("登录窗口已关闭，自动获取系统访问令牌已停止".into());
            }
            if let Some(hwnd) = foreground_chrome() {
                if bound.is_none() {
                    bound = ConnectionWindow::capture(automation, hwnd, &dir, &before, &marked_url)
                        .or_else(|| {
                            ConnectionWindow::capture(
                                automation,
                                hwnd,
                                &dir,
                                &before,
                                "https://agentrouter.org/login",
                            )
                        });
                }
                if let Some(window) = &bound {
                    if !login_invoked && window.owns(hwnd, window_pid(hwnd)) {
                        if let Some(provider) = login {
                            if let Ok(Some(button)) = login_button(
                                automation,
                                hwnd,
                                "https://agentrouter.org/login",
                                provider,
                            ) {
                                login_invoked = true;
                                unsafe { button.Invoke() }
                                    .map_err(|_| "请在本次 Chrome 窗口中确认登录方式")?;
                                continue;
                            }
                        }
                    }
                    if let Ok(Some(page)) = console_page(automation, window, hwnd) {
                        let doc = &page.doc;
                        let fresh = || page.fresh(automation, window);
                        if let Ok(Some(action)) = named_action(
                            automation,
                            doc,
                            UIA_ButtonControlTypeId,
                            &["关闭公告", "Close announcement"],
                            false,
                        ) {
                            if fresh() {
                                action.invoke().map_err(|_| "无法关闭官网公告")?;
                            }
                        } else if !personal_address(&page.address) {
                            if let Ok(Some(action)) = personal_action(automation, doc) {
                                if fresh() {
                                    action.invoke().map_err(|_| "无法进入个人设置页")?;
                                }
                            }
                        } else if let Ok(Some(id)) = document_account_id(automation, doc) {
                            if !fresh() {
                                continue;
                            }
                            // Validate the live ticket and account before reading or rotating a token.
                            check(Some(id))?;
                            verify_expected_account(expected, id)?;
                            verify_generated_account(generated_for, id)?;
                            if let Some(token) = can_read_token(expected, generated_for)
                                .then(|| system_token(automation, doc).ok().flatten())
                                .flatten()
                            {
                                if previous_token.as_ref() != Some(&token)
                                    && fresh()
                                    && document_account_id(automation, doc).ok().flatten()
                                        == Some(id)
                                {
                                    check(Some(id))?;
                                    return Ok(NewCredentials { id, token });
                                }
                            }
                            if let Ok(Some(action)) = named_action(
                                automation,
                                doc,
                                UIA_TabItemControlTypeId,
                                &["安全设置", "Security Settings"],
                                true,
                            ) {
                                if fresh() {
                                    action.invoke().map_err(|_| "无法进入安全设置")?;
                                }
                            } else if generated_for.is_none() {
                                if let Ok(Some(action)) = named_action(
                                    automation,
                                    doc,
                                    UIA_ButtonControlTypeId,
                                    generation_captions(expected),
                                    false,
                                ) {
                                    if fresh()
                                        && document_account_id(automation, doc).ok().flatten()
                                            == Some(id)
                                    {
                                        check(Some(id))?;
                                        // Scroll is reversible; generation is invoked at most once.
                                        if !matches!(&action, SiteAction::Scroll(_)) {
                                            if expected.is_some() {
                                                previous_token =
                                                    system_token(automation, doc).ok().flatten();
                                            }
                                            generated_for = Some(id);
                                            deadline = Instant::now() + Duration::from_secs(45);
                                        }
                                        action.invoke().map_err(|_| {
                                            "无法完成生成令牌操作，请在官网查看结果后手动关联"
                                        })?;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            thread::sleep(Duration::from_millis(350));
        }
        Err(if generated_for.is_some() {
            "未识别到生成的系统访问令牌，请更换 VPN 节点后重试，或在 CC Switch 手动关联。".into()
        } else {
            "等待自动关联已结束。请让本次 Chrome 窗口中已登录的 AgentRouter 标签页保持在前台后重试，或在 CC Switch 手动关联。".into()
        })
    })
}

fn personal_address(address: &str) -> bool {
    url::Url::parse(address)
        .is_ok_and(|url| super::super::AR.owns(address) && url.path() == "/console/personal")
}

fn console_page(
    automation: &IUIAutomation,
    bound: &ConnectionWindow,
    hwnd: HWND,
) -> WinResult<Option<ConnectionPage>> {
    let pid = window_pid(hwnd);
    if !bound.owns(hwnd, pid) {
        return Ok(None);
    }
    unsafe {
        let window = automation.ElementFromHandle(hwnd)?;
        let documents = window.FindAll(
            TreeScope_Descendants,
            &control_type(automation, UIA_DocumentControlTypeId)?,
        )?;
        let walker = automation.ControlViewWalker()?;
        let mut visible = None;
        for i in 0..documents.Length()? {
            let doc = documents.GetElement(i)?;
            if doc.CurrentIsOffscreen()?.as_bool() {
                continue;
            }
            let mut parent = walker.GetParentElement(&doc)?;
            while !automation.CompareElements(&window, &parent)?.as_bool()
                && parent.CurrentControlType()? != UIA_DocumentControlTypeId
            {
                parent = walker.GetParentElement(&parent)?;
            }
            // Ignore embedded documents and hidden tabs. An ambiguous browser
            // snapshot is retried before any site control can be invoked.
            if !automation.CompareElements(&window, &parent)?.as_bool() {
                continue;
            }
            if visible.is_some() {
                return Ok(None);
            }
            visible = Some(doc);
        }
        let Some(doc) = visible else {
            return Ok(None);
        };
        let Some(address) = value(&doc) else {
            return Ok(None);
        };
        let Some(tab) = bound.selected_console_tab(
            hwnd,
            pid,
            &address,
            selected_browser_tab(automation, &window),
        ) else {
            return Ok(None);
        };
        Ok(Some(ConnectionPage { tab, doc, address }))
    }
}

fn own_document(
    automation: &IUIAutomation,
    doc: &IUIAutomationElement,
    element: &IUIAutomationElement,
) -> WinResult<bool> {
    unsafe {
        let walker = automation.ControlViewWalker()?;
        let mut parent = walker.GetParentElement(element)?;
        while parent.CurrentControlType()? != UIA_DocumentControlTypeId {
            parent = walker.GetParentElement(&parent)?;
        }
        Ok(automation.CompareElements(doc, &parent)?.as_bool())
    }
}

fn caption_matches(label: &str, captions: &[&str]) -> bool {
    let compact: String = label.chars().filter(|c| !c.is_whitespace()).collect();
    captions.iter().any(|caption| {
        let caption: String = caption.chars().filter(|c| !c.is_whitespace()).collect();
        compact.eq_ignore_ascii_case(&caption)
            || ["key", "close", "shield", "shield_check"]
                .iter()
                .any(|icon| {
                    compact
                        .strip_prefix(icon)
                        .is_some_and(|text| text.eq_ignore_ascii_case(&caption))
                })
    })
}

fn visible_action(element: &IUIAutomationElement, select: bool) -> WinResult<Option<SiteAction>> {
    unsafe {
        if !element.CurrentIsEnabled()?.as_bool() {
            return Ok(None);
        }
        if element.CurrentIsOffscreen()?.as_bool() {
            return element
                .GetCurrentPatternAs(UIA_ScrollItemPatternId)
                .map(SiteAction::Scroll)
                .map(Some);
        }
        if select {
            let pattern: IUIAutomationSelectionItemPattern =
                element.GetCurrentPatternAs(UIA_SelectionItemPatternId)?;
            if pattern.CurrentIsSelected()?.as_bool() {
                return Ok(None);
            }
            return Ok(Some(SiteAction::Select(pattern)));
        }
        Ok(SiteAction::from_element(element, false))
    }
}

fn named_action(
    automation: &IUIAutomation,
    doc: &IUIAutomationElement,
    kind: UIA_CONTROLTYPE_ID,
    captions: &[&str],
    select: bool,
) -> WinResult<Option<SiteAction>> {
    unsafe {
        let elements = doc.FindAll(TreeScope_Descendants, &control_type(automation, kind)?)?;
        let mut found = None;
        for i in 0..elements.Length()? {
            let element = elements.GetElement(i)?;
            if !caption_matches(&element.CurrentName()?.to_string(), captions)
                || !own_document(automation, doc, &element)?
            {
                continue;
            }
            if let Some(action) = visible_action(&element, select)? {
                if found.is_some() {
                    return Ok(None);
                }
                found = Some(action);
            }
        }
        Ok(found)
    }
}

fn personal_action(
    automation: &IUIAutomation,
    doc: &IUIAutomationElement,
) -> WinResult<Option<SiteAction>> {
    unsafe {
        let links = doc.FindAll(
            TreeScope_Descendants,
            &control_type(automation, UIA_HyperlinkControlTypeId)?,
        )?;
        for i in 0..links.Length()? {
            let link = links.GetElement(i)?;
            if value(&link).as_deref() == Some(PERSONAL) && own_document(automation, doc, &link)? {
                if let Some(action) = visible_action(&link, false)? {
                    return Ok(Some(action));
                }
            }
        }
        Ok(None)
    }
}

fn id_text(label: &str, sibling: Option<&str>) -> Option<i64> {
    let digits = label.trim().strip_prefix("ID:")?.trim();
    let digits = if digits.is_empty() {
        sibling?.trim()
    } else {
        digits
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<i64>().ok().filter(|id| *id > 0)
}

pub(super) fn document_account_id(
    automation: &IUIAutomation,
    doc: &IUIAutomationElement,
) -> WinResult<Option<i64>> {
    unsafe {
        let condition = automation.CreatePropertyConditionEx(
            UIA_NamePropertyId,
            &VARIANT::from("ID:"),
            PropertyConditionFlags_MatchSubstring,
        )?;
        let labels = doc.FindAll(
            TreeScope_Descendants,
            &automation.CreateAndCondition(
                &condition,
                &control_type(automation, UIA_TextControlTypeId)?,
            )?,
        )?;
        let walker = automation.ControlViewWalker()?;
        let mut found = None;
        for i in 0..labels.Length()? {
            let label = labels.GetElement(i)?;
            if !own_document(automation, doc, &label)? {
                continue;
            }
            let text = label.CurrentName()?.to_string();
            let sibling = walker
                .GetNextSiblingElement(&label)
                .ok()
                .and_then(|next| next.CurrentName().ok())
                .map(|name| name.to_string());
            if let Some(id) = id_text(&text, sibling.as_deref()) {
                if found.is_some_and(|previous| previous != id) {
                    return Ok(None);
                }
                found = Some(id);
            }
        }
        Ok(found)
    }
}

fn token_text(text: &str) -> Option<String> {
    let text = text.trim();
    (text.len() >= 16
        && text.len() <= 2048
        && text.bytes().all(|b| b.is_ascii_graphic())
        && !text.contains(['*', '•', '…'])
        && !text.starts_with("sk-"))
    .then(|| text.to_owned())
}

fn system_token(
    automation: &IUIAutomation,
    doc: &IUIAutomationElement,
) -> WinResult<Option<String>> {
    unsafe {
        let texts = doc.FindAll(
            TreeScope_Descendants,
            &control_type(automation, UIA_TextControlTypeId)?,
        )?;
        let walker = automation.ControlViewWalker()?;
        for i in 0..texts.Length()? {
            let label = texts.GetElement(i)?;
            if !caption_matches(
                &label.CurrentName()?.to_string(),
                &["系统访问令牌", "System Access Token"],
            ) || !own_document(automation, doc, &label)?
            {
                continue;
            }
            let mut parent = walker.GetParentElement(&label)?;
            while !automation.CompareElements(&parent, doc)?.as_bool() {
                let inputs = parent.FindAll(
                    TreeScope_Descendants,
                    &control_type(automation, UIA_EditControlTypeId)?,
                )?;
                let mut found: Option<String> = None;
                for j in 0..inputs.Length()? {
                    let input = inputs.GetElement(j)?;
                    if input.CurrentIsPassword()?.as_bool()
                        || !own_document(automation, doc, &input)?
                    {
                        continue;
                    }
                    let read_only = input
                        .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                        .and_then(|pattern| pattern.CurrentIsReadOnly())
                        .is_ok_and(|value| value.as_bool());
                    if !read_only {
                        continue;
                    }
                    if let Some(token) = value(&input).and_then(|text| token_text(&text)) {
                        if found.as_ref().is_some_and(|previous| previous != &token) {
                            return Ok(None);
                        }
                        found = Some(token);
                    }
                }
                if found.is_some() {
                    return Ok(found);
                }
                parent = walker.GetParentElement(&parent)?;
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_both_original_and_new_selected_console_tabs() {
        let window = ConnectionWindow {
            hwnd: HWND(1usize as _),
            pid: 42,
        };
        let original_tab = 11;
        let oauth_return_tab = 22;
        for (selected_tab, address) in [
            (
                original_tab,
                "https://agentrouter.org/console/personal?ccswitch_connect=test",
            ),
            (original_tab, "https://agentrouter.org/console"),
            (oauth_return_tab, "https://agentrouter.org/console"),
            (oauth_return_tab, "https://agentrouter.org/console/personal"),
            (original_tab, "https://agentrouter.org/console/personal"),
        ] {
            assert_eq!(
                window.selected_console_tab(window.hwnd, window.pid, address, Some(selected_tab)),
                Some(selected_tab),
                "selected tab {selected_tab} at {address}"
            );
        }
    }

    #[test]
    fn tab_following_stays_inside_the_verified_window_profile_and_origin() {
        let window = ConnectionWindow {
            hwnd: HWND(1usize as _),
            pid: 42,
        };
        let official = "https://agentrouter.org/console/personal";
        assert_eq!(
            window.selected_console_tab(HWND(2usize as _), 42, official, Some(22)),
            None
        );
        assert_eq!(
            window.selected_console_tab(window.hwnd, 43, official, Some(22)),
            None
        );
        assert_eq!(
            window.selected_console_tab::<i32>(window.hwnd, 42, official, None),
            None
        );
        for address in [
            "https://github.com/console",
            "http://agentrouter.org/console",
            "https://agentrouter.org.example.com/console",
            "https://agentrouter.org:8443/console",
            "https://name@agentrouter.org/console",
            "https://agentrouter.org/login",
            "https://agentrouter.org/console-fake",
        ] {
            assert_eq!(
                window.selected_console_tab(window.hwnd, 42, address, Some(22)),
                None,
                "{address}"
            );
        }
    }

    #[test]
    fn switching_tabs_after_generation_cannot_associate_a_different_account() {
        assert!(verify_generated_account(None, 849556).is_ok());
        assert!(verify_generated_account(Some(849556), 849556).is_ok());
        assert!(verify_generated_account(Some(849556), 850249).is_err());
    }

    #[test]
    fn reads_id_from_combined_or_adjacent_accessibility_labels() {
        assert_eq!(id_text("ID: 850249", None), Some(850249));
        assert_eq!(id_text("ID:", Some(" 850249 ")), Some(850249));
        for (label, sibling) in [
            ("ID: 0", None),
            ("ID: -1", None),
            ("ID:", Some("余额")),
            ("Request ID: 12", None),
        ] {
            assert_eq!(id_text(label, sibling), None);
        }
    }

    #[test]
    fn generates_only_with_the_exact_system_token_caption() {
        assert!(caption_matches(
            "key 生成令牌",
            &["生成令牌", "Generate Token"]
        ));
        assert!(caption_matches(
            "Generate Token",
            &["生成令牌", "Generate Token"]
        ));
        assert!(!caption_matches(
            "重新生成",
            &["生成令牌", "Generate Token"]
        ));
        assert!(!caption_matches(
            "Regenerate",
            &["生成令牌", "Generate Token"]
        ));
        assert!(!caption_matches(
            "创建 API 令牌",
            &["生成令牌", "Generate Token"]
        ));
    }

    #[test]
    fn accepts_unmasked_system_tokens_and_rejects_password_placeholders() {
        assert_eq!(
            token_text("0123456789abcdef0123456789abcdef").as_deref(),
            Some("0123456789abcdef0123456789abcdef")
        );
        for value in [
            "",
            "点击生成令牌",
            "********0123456789abcdef",
            "sk-0123456789abcdef0123456789abcdef",
            "0123456789abcdef 0123456789abcdef",
        ] {
            assert!(token_text(value).is_none());
        }
    }
    #[test]
    fn only_a_live_ticket_for_an_unregistered_account_can_generate() {
        let ticket = uuid::Uuid::new_v4();
        assert!(verify_pending_account(ticket, Some(ticket), false).is_ok());
        assert!(verify_pending_account(ticket, Some(ticket), true).is_err());
        assert!(verify_pending_account(ticket, None, false).is_err());
        assert!(verify_pending_account(ticket, Some(uuid::Uuid::new_v4()), false).is_err());
    }

    #[test]
    fn cancellation_stops_before_any_browser_is_launched() {
        let result = connect_new_account(
            PathBuf::from("never-launch.exe"),
            uuid::Uuid::new_v4(),
            |_| Err("cancelled".into()),
        );
        assert!(matches!(result, Err(error) if error == "cancelled"));
    }

    #[test]
    fn existing_account_refresh_checks_identity_before_generation() {
        assert!(verify_expected_account(Some(778172), 778172).is_ok());
        assert!(verify_expected_account(Some(778172), 849556).is_err());
        assert!(verify_expected_account(None, 849556).is_ok());
    }

    #[test]
    fn expired_account_refresh_requires_generation_before_reading_a_token() {
        assert!(!can_read_token(Some(778172), None));
        assert!(!can_read_token(Some(778172), Some(849556)));
        assert!(can_read_token(Some(778172), Some(778172)));
        assert!(can_read_token(None, None));
        assert!(caption_matches(
            "Regenerate Token",
            generation_captions(Some(778172))
        ));
        assert!(!caption_matches(
            "Regenerate Token",
            generation_captions(None)
        ));
    }

    #[test]
    fn removed_account_refresh_stops_before_launching_chrome() {
        let result = refresh_account_token(
            PathBuf::from("never-launch.exe"),
            "778172".into(),
            778172,
            LoginProvider::Linuxdo,
            |_| Err("removed".into()),
        );
        assert!(matches!(result, Err(error) if error == "removed"));
    }
}
