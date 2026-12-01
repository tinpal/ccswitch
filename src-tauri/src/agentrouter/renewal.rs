use super::{credential, credential_target, http_api::renew_access_token, read, ACCOUNTS_LOCK};
use crate::services::skill_repo_tokens::wincred;
use std::{collections::BTreeMap, time::Duration};

const RENEW_AFTER_SECONDS: i64 = 6 * 60 * 60;
const CHECK_INTERVAL: Duration = Duration::from_secs(15 * 60);

struct PendingRenewal {
    old: String,
    replacement: String,
}

pub(crate) fn start() {
    tauri::async_runtime::spawn(async {
        let mut timer = tokio::time::interval(CHECK_INTERVAL);
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut pending = BTreeMap::new();
        loop {
            timer.tick().await;
            let state = match read() {
                Ok(state) => state,
                Err(error) => {
                    log::warn!("AgentRouter 无法检查系统访问令牌: {error}");
                    continue;
                }
            };
            pending.retain(|id, _| state.accounts.contains_key(id));
            for &id in state.accounts.keys() {
                match check_account(id, &mut pending).await {
                    Ok(true) => log::info!("AgentRouter #{id} 已自动更换系统访问令牌"),
                    Ok(false) => {}
                    Err(error) => log::warn!("AgentRouter #{id} 系统访问令牌换签失败: {error}"),
                }
            }
        }
    });
}

fn renewal_due(last_written: i64, now: i64) -> bool {
    now < last_written || now.saturating_sub(last_written) >= RENEW_AFTER_SECONDS
}

async fn check_account(
    id: i64,
    pending: &mut BTreeMap<i64, PendingRenewal>,
) -> Result<bool, String> {
    let target = credential_target(id);
    let Some((old, last_written)) =
        wincred::read_with_last_written(&target).map_err(|error| error.to_string())?
    else {
        pending.remove(&id);
        return Ok(false);
    };
    if !pending.contains_key(&id) && !renewal_due(last_written, chrono::Utc::now().timestamp()) {
        return Ok(false);
    }

    // Serialize issuance and storage against proxy lookups, reimport, and removal.
    let _lock = ACCOUNTS_LOCK.lock().await;
    if !read()?.accounts.contains_key(&id)
        || wincred::read(&target)
            .map_err(|error| error.to_string())?
            .as_deref()
            != Some(old.as_str())
    {
        return Ok(false);
    }
    if pending.get(&id).is_some_and(|renewal| renewal.old != old) {
        pending.remove(&id);
        return Ok(false);
    }
    if !pending.contains_key(&id) {
        let replacement = renew_access_token(id, &old).await?;
        pending.insert(id, PendingRenewal { old, replacement });
    }

    // Keep the received token for the next pass if Credential Manager is temporarily unavailable.
    // Issuing another token would lose the only valid credential.
    credential(id, Some(Some(&pending[&id].replacement)))?;
    pending.remove(&id);
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_credential_age_to_schedule_renewal() {
        let written = 1_800_000_000;
        assert!(!renewal_due(written, written));
        assert!(!renewal_due(written, written + RENEW_AFTER_SECONDS - 1));
        assert!(renewal_due(written, written + RENEW_AFTER_SECONDS));
        assert!(renewal_due(written, written + RENEW_AFTER_SECONDS * 2));
        assert!(renewal_due(written, written - 1));
    }
}
