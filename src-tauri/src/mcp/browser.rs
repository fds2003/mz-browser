use serde_json::Value;
use std::time::Duration;

use super::{bidi_page, cdp, cdp_act, error::McpToolError, server::McpServer};

/// No per-site list: every http(s) page of an authorized environment is in scope.
const ANY_SITE: &[String] = &[];

/// Reads tabs (`page_id == None`) or one page snapshot from an authorized, running environment.
pub(crate) async fn read_page(
    service: &McpServer,
    env_uuid: &str,
    page_id: Option<&str>,
) -> Result<Value, McpToolError> {
    service.require_environment(env_uuid).await?;
    let _slot = service
        .config()
        .read_slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| McpToolError::upstream("Browser read capacity reached; retry later"))?;
    if !service.config().access.page_tools_enabled {
        return Err(McpToolError::forbidden("Page tools are disabled"));
    }
    let origins = ANY_SITE;
    let endpoint = service
        .bridge()
        .get_environment_cdp_endpoint(env_uuid)
        .await?
        .and_then(|endpoint| endpoint.browser_ws_url)
        .ok_or_else(|| McpToolError::invalid_params("Environment is not running"))?;
    let action = if page_id.is_some() { "snapshot" } else { "tabs" };
    let full_access = service.config().access.full_page_access_enabled;
    // Firefox 环境给的是共用 BiDi 会话的地址，Chromium 环境是 CDP 地址
    let read = async {
        if bidi_page::is_gecko_endpoint(&endpoint) {
            bidi_page::read(&endpoint, origins, page_id, full_access).await
        } else {
            cdp::read(&endpoint, origins, page_id, full_access).await
        }
    };
    let result = tokio::time::timeout(Duration::from_secs(20), read)
    .await
    .map_err(|_| McpToolError::upstream("Browser read timed out"))
    .and_then(|result| result);
    log::info!(
        "MCP browser read env={} action={} success={}",
        env_uuid,
        action,
        result.is_ok()
    );
    let data = result?;
    // Recheck session and authorization before releasing page content.
    service.require_environment(env_uuid).await?;
    Ok(data)
}

async fn run_page_read<F, Fut>(
    service: &McpServer,
    env_uuid: &str,
    action: &'static str,
    runner: F,
) -> Result<Value, McpToolError>
where
    F: FnOnce(String, bool) -> Fut,
    Fut: std::future::Future<Output = Result<Value, McpToolError>>,
{
    service.require_environment(env_uuid).await?;
    let _slot = service
        .config()
        .read_slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| McpToolError::upstream("Browser read capacity reached; retry later"))?;
    if !service.config().access.page_tools_enabled {
        return Err(McpToolError::forbidden("Page tools are disabled"));
    }
    let endpoint = service
        .bridge()
        .get_environment_cdp_endpoint(env_uuid)
        .await?
        .and_then(|endpoint| endpoint.browser_ws_url)
        .ok_or_else(|| McpToolError::invalid_params("Environment is not running"))?;
    let full_access = service.config().access.full_page_access_enabled;
    let result = tokio::time::timeout(Duration::from_secs(20), runner(endpoint, full_access))
        .await
        .map_err(|_| McpToolError::upstream("Browser read timed out"))
        .and_then(|result| result);
    log::info!("MCP browser read env={} action={} success={}", env_uuid, action, result.is_ok());
    let data = result?;
    service.require_environment(env_uuid).await?;
    Ok(data)
}

pub(crate) async fn screenshot_page(
    service: &McpServer,
    env_uuid: &str,
    page_id: &str,
    full_page: bool,
    format: &str,
) -> Result<Value, McpToolError> {
    let page_id = page_id.to_string();
    let format = format.to_string();
    run_page_read(service, env_uuid, "screenshot", move |endpoint, full_access| async move {
        if bidi_page::is_gecko_endpoint(&endpoint) {
            bidi_page::read_screenshot(&endpoint, ANY_SITE, &page_id, full_page, &format, full_access).await
        } else {
            cdp::read_screenshot(&endpoint, ANY_SITE, &page_id, full_page, &format, full_access).await
        }
    })
    .await
}

pub(crate) async fn extract_page(
    service: &McpServer,
    env_uuid: &str,
    page_id: &str,
    selector: Option<&str>,
    max_chars: usize,
) -> Result<Value, McpToolError> {
    let page_id = page_id.to_string();
    let selector = selector.map(ToOwned::to_owned);
    run_page_read(service, env_uuid, "extract", move |endpoint, full_access| async move {
        if bidi_page::is_gecko_endpoint(&endpoint) {
            bidi_page::read_extract(&endpoint, ANY_SITE, &page_id, selector.as_deref(), max_chars, full_access).await
        } else {
            cdp::read_extract(&endpoint, ANY_SITE, &page_id, selector.as_deref(), max_chars, full_access).await
        }
    })
    .await
}

pub(crate) async fn wait_for_page(
    service: &McpServer,
    env_uuid: &str,
    page_id: &str,
    selector: Option<&str>,
    text: Option<&str>,
    timeout_ms: u64,
) -> Result<Value, McpToolError> {
    let page_id = page_id.to_string();
    let selector = selector.map(ToOwned::to_owned);
    let text = text.map(ToOwned::to_owned);
    run_page_read(service, env_uuid, "wait_for", move |endpoint, full_access| async move {
        if bidi_page::is_gecko_endpoint(&endpoint) {
            bidi_page::read_wait_for(
                &endpoint,
                ANY_SITE,
                &page_id,
                selector.as_deref(),
                text.as_deref(),
                timeout_ms,
                full_access,
            )
            .await
        } else {
            cdp::read_wait_for(
                &endpoint,
                ANY_SITE,
                &page_id,
                selector.as_deref(),
                text.as_deref(),
                timeout_ms,
                full_access,
            )
            .await
        }
    })
    .await
}

/// One page action of the "act" tier.
pub(crate) enum ActOp<'a> {
    Navigate { page_id: &'a str, url: &'a str },
    OpenTab { url: &'a str },
    Click { page_id: &'a str, node_id: &'a str },
    Type { page_id: &'a str, node_id: &'a str, text: &'a str, clear: bool, submit: bool },
    PressKey { page_id: &'a str, key: &'a str },
    Scroll { page_id: &'a str, direction: &'a str, amount: i64 },
    ReadField { page_id: &'a str, node_id: &'a str },
}

impl ActOp<'_> {
    fn name(&self) -> &'static str {
        match self {
            Self::Navigate { .. } => "navigate",
            Self::OpenTab { .. } => "open_tab",
            Self::Click { .. } => "click",
            Self::Type { .. } => "type",
            Self::PressKey { .. } => "press_key",
            Self::Scroll { .. } => "scroll",
            Self::ReadField { .. } => "read_field",
        }
    }
}

/// Runs a page action in an authorized, running environment (http/https pages only).
pub(crate) async fn act(
    service: &McpServer,
    env_uuid: &str,
    op: ActOp<'_>,
) -> Result<Value, McpToolError> {
    if matches!(op, ActOp::ReadField { .. }) {
        service.require_full_access().await?;
    } else {
        service.require_act().await?;
    }
    service.require_environment(env_uuid).await?;
    let _slot = service
        .config()
        .read_slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| McpToolError::upstream("Browser capacity reached; retry later"))?;
    let origins = ANY_SITE;
    let endpoint = service
        .bridge()
        .get_environment_cdp_endpoint(env_uuid)
        .await?
        .and_then(|endpoint| endpoint.browser_ws_url)
        .ok_or_else(|| McpToolError::invalid_params("Environment is not running"))?;
    let name = op.name();
    let full_access = service.config().access.full_page_access_enabled;
    if bidi_page::is_gecko_endpoint(&endpoint) {
        let run_gecko = async {
            let mut page = bidi_page::BidiPage::connect(&endpoint, full_access).await?;
            let result = match op {
                ActOp::Navigate { page_id, url } => bidi_page::navigate(&mut page, origins, page_id, url).await,
                ActOp::OpenTab { url } => bidi_page::open_tab(&mut page, origins, url).await,
                ActOp::Click { page_id, node_id } => bidi_page::click(&mut page, origins, page_id, node_id).await,
                ActOp::Type { page_id, node_id, text, clear, submit } => {
                    bidi_page::type_text(&mut page, origins, page_id, node_id, text, clear, submit).await
                }
                ActOp::PressKey { page_id, key } => bidi_page::press_key(&mut page, origins, page_id, key).await,
                ActOp::Scroll { page_id, direction, amount } => {
                    bidi_page::scroll(&mut page, origins, page_id, direction, amount).await
                }
                ActOp::ReadField { page_id, node_id } => bidi_page::read_field(&mut page, origins, page_id, node_id).await,
            };
            page.close().await;
            result
        };
        let result = tokio::time::timeout(Duration::from_secs(20), run_gecko)
            .await
            .map_err(|_| McpToolError::upstream("Browser action timed out"))
            .and_then(|result| result);
        log::info!("MCP browser act env={} action={} success={}", env_uuid, name, result.is_ok());
        let data = result?;
        service.require_environment(env_uuid).await?;
        return Ok(data);
    }
    let run = async {
        let mut conn = cdp::CdpConnection::connect(&endpoint)
            .await?
            .with_full_access(service.config().access.full_page_access_enabled);
        let result = match op {
            ActOp::Navigate { page_id, url } => {
                cdp_act::navigate(&mut conn, origins, page_id, url).await
            }
            ActOp::OpenTab { url } => cdp_act::open_tab(&mut conn, origins, url).await,
            ActOp::Click { page_id, node_id } => {
                cdp_act::click(&mut conn, origins, page_id, node_id).await
            }
            ActOp::Type { page_id, node_id, text, clear, submit } => {
                cdp_act::type_text(&mut conn, origins, page_id, node_id, text, clear, submit).await
            }
            ActOp::PressKey { page_id, key } => {
                cdp_act::press_key(&mut conn, origins, page_id, key).await
            }
            ActOp::Scroll { page_id, direction, amount } => {
                cdp_act::scroll(&mut conn, origins, page_id, direction, amount).await
            }
            ActOp::ReadField { page_id, node_id } => {
                cdp_act::read_field(&mut conn, origins, page_id, node_id).await
            }
        };
        conn.close().await;
        result
    };
    let result = tokio::time::timeout(Duration::from_secs(20), run)
        .await
        .map_err(|_| McpToolError::upstream("Browser action timed out"))
        .and_then(|result| result);
    // never log typed text or full URLs
    log::info!("MCP browser act env={} action={} success={}", env_uuid, name, result.is_ok());
    let data = result?;
    service.require_environment(env_uuid).await?;
    Ok(data)
}

pub(crate) fn select_bound_account<'a>(
    accounts: &'a [business::dto::PlatformAccountDto],
    account_index: Option<usize>,
    platform_hint: Option<&str>,
) -> Result<&'a business::dto::PlatformAccountDto, McpToolError> {
    if accounts.is_empty() {
        return Err(McpToolError::invalid_params(
            "Environment has no bound accounts",
        ));
    }
    if let Some(hint) = platform_hint.map(str::trim).filter(|s| !s.is_empty()) {
        let needle = hint.to_lowercase();
        return accounts
            .iter()
            .find(|acc| {
                acc.platform_url.to_lowercase().contains(&needle)
                    || acc
                        .platform_name
                        .as_deref()
                        .is_some_and(|name| name.to_lowercase().contains(&needle))
            })
            .ok_or_else(|| {
                McpToolError::invalid_params("No bound account matches platform_hint")
            });
    }
    let idx = account_index.unwrap_or(0);
    accounts.get(idx).ok_or_else(|| {
        McpToolError::invalid_params("account_index is out of range for bound accounts")
    })
}

/// Fills a bound platform account's username and/or password into an authorized page without
/// exposing the plaintext secret back to the caller.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn fill_bound_account(
    service: &McpServer,
    env_uuid: &str,
    page_id: &str,
    username_node_id: Option<&str>,
    password_node_id: Option<&str>,
    account_index: Option<usize>,
    platform_hint: Option<&str>,
    clear: bool,
    submit: bool,
) -> Result<Value, McpToolError> {
    service.require_act().await?;
    service.require_environment(env_uuid).await?;
    let _slot = service
        .config()
        .read_slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| McpToolError::upstream("Browser capacity reached; retry later"))?;

    let accounts = service.bridge().get_environment_accounts(env_uuid).await?;
    let account = select_bound_account(&accounts, account_index, platform_hint)?;

    let username = if username_node_id.is_some() {
        if account.account.is_empty() {
            return Err(McpToolError::invalid_params("Bound account username is empty"));
        }
        Some(account.account.clone())
    } else {
        None
    };

    let password = if password_node_id.is_some() {
        let pwd = account
            .password
            .as_deref()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| McpToolError::invalid_params("Bound account has no password"))?;
        Some(pwd.to_string())
    } else {
        None
    };

    let platform_name = account.platform_name.clone();
    let platform_url = account.platform_url.clone();

    let endpoint = service
        .bridge()
        .get_environment_cdp_endpoint(env_uuid)
        .await?
        .and_then(|endpoint| endpoint.browser_ws_url)
        .ok_or_else(|| McpToolError::invalid_params("Environment is not running"))?;

    let full_access = service.config().access.full_page_access_enabled;
    let fill_fut = async {
        if bidi_page::is_gecko_endpoint(&endpoint) {
            let mut page = bidi_page::BidiPage::connect(&endpoint, full_access).await?;
            let res: Result<Value, McpToolError> = async {
                let mut state = serde_json::json!({ "ok": true, "pageId": page_id });
                if let (Some(node_id), Some(user)) = (username_node_id, username.as_deref()) {
                    state = bidi_page::type_text(
                        &mut page,
                        ANY_SITE,
                        page_id,
                        node_id,
                        user,
                        clear,
                        submit && password_node_id.is_none(),
                    )
                    .await?;
                }
                if let (Some(node_id), Some(pwd)) = (password_node_id, password.as_deref()) {
                    state = bidi_page::type_text(
                        &mut page,
                        ANY_SITE,
                        page_id,
                        node_id,
                        pwd,
                        clear,
                        submit,
                    )
                    .await?;
                }
                Ok(state)
            }
            .await;
            page.close().await;
            res
        } else {
            let mut conn = cdp::CdpConnection::connect(&endpoint)
                .await?
                .with_full_access(full_access);
            let res: Result<Value, McpToolError> = async {
                let mut state = serde_json::json!({ "ok": true, "pageId": page_id });
                if let (Some(node_id), Some(user)) = (username_node_id, username.as_deref()) {
                    state = cdp_act::type_text(
                        &mut conn,
                        ANY_SITE,
                        page_id,
                        node_id,
                        user,
                        clear,
                        submit && password_node_id.is_none(),
                    )
                    .await?;
                }
                if let (Some(node_id), Some(pwd)) = (password_node_id, password.as_deref()) {
                    state = cdp_act::type_text(
                        &mut conn,
                        ANY_SITE,
                        page_id,
                        node_id,
                        pwd,
                        clear,
                        submit,
                    )
                    .await?;
                }
                Ok(state)
            }
            .await;
            conn.close().await;
            res
        }
    };

    let result = tokio::time::timeout(Duration::from_secs(20), fill_fut)
        .await
        .map_err(|_| McpToolError::upstream("Browser action timed out"))
        .and_then(|r| r);

    log::info!(
        "MCP browser act env={} action=fill_bound_account success={}",
        env_uuid,
        result.is_ok()
    );
    let mut data = result?;
    if let Some(obj) = data.as_object_mut() {
        obj.remove("typedChars");
        obj.insert("filledUsername".into(), serde_json::json!(username_node_id.is_some()));
        obj.insert("filledPassword".into(), serde_json::json!(password_node_id.is_some()));
        obj.insert("platformUrl".into(), serde_json::json!(platform_url));
        obj.insert("platformName".into(), serde_json::json!(platform_name));
    }
    service.require_environment(env_uuid).await?;
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::select_bound_account;
    use business::dto::PlatformAccountDto;
    use chrono::Utc;
    use uuid::Uuid;

    fn sample_account(url: &str, name: Option<&str>, user: &str, pwd: Option<&str>) -> PlatformAccountDto {
        let now = Utc::now();
        PlatformAccountDto {
            id: 1,
            uuid: Uuid::new_v4(),
            platform_url: url.to_string(),
            platform_name: name.map(ToOwned::to_owned),
            account: user.to_string(),
            password: pwd.map(ToOwned::to_owned),
            status: "active".to_string(),
            remark: None,
            usage_count: None,
            environments_count: None,
            last_used_at: None,
            created_at: now,
            updated_at: now,
            deleted_at: None,
        }
    }

    #[test]
    fn select_bound_account_supports_hint_and_index() {
        let accounts = vec![
            sample_account("https://github.com/login", Some("GitHub"), "alice", Some("s3cr3t")),
            sample_account("https://x.com/i/flow/login", Some("Twitter / X"), "bob", Some("p@ss")),
        ];
        let by_hint = select_bound_account(&accounts, None, Some("twitter")).unwrap();
        assert_eq!(by_hint.account, "bob");

        let by_idx = select_bound_account(&accounts, Some(0), None).unwrap();
        assert_eq!(by_idx.account, "alice");

        assert!(select_bound_account(&accounts, Some(5), None).is_err());
        assert!(select_bound_account(&[], None, None).is_err());
    }
}
