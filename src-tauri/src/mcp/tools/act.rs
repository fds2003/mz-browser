//! Page-action tools (the "act" tier). Registered only when the user turned them on, and every
//! call is limited to authorized environments and http(s) pages.
use std::borrow::Cow;

use rmcp::{
    handler::server::router::tool::{AsyncTool, ToolBase, ToolRoute, ToolRouter},
    schemars::JsonSchema,
};
use serde::Deserialize;

use super::agent::ReadOutput;
use crate::mcp::{
    browser::{self, ActOp},
    error::McpToolError,
    server::McpServer,
};

pub(crate) struct Navigate;
pub(crate) struct OpenTab;
pub(crate) struct Click;
pub(crate) struct Type;
pub(crate) struct PressKey;
pub(crate) struct Scroll;
pub(crate) struct FillBoundAccount;
pub(crate) struct ReadField;

pub fn routes() -> Vec<ToolRoute<McpServer>> {
    ToolRouter::new()
        .with_async_tool::<Navigate>()
        .with_async_tool::<OpenTab>()
        .with_async_tool::<Click>()
        .with_async_tool::<Type>()
        .with_async_tool::<PressKey>()
        .with_async_tool::<Scroll>()
        .with_async_tool::<FillBoundAccount>()
        .into_iter()
        .collect()
}

/// Extra tools of the highest tier (real input and password content).
pub fn full_access_routes() -> Vec<ToolRoute<McpServer>> {
    ToolRouter::new().with_async_tool::<ReadField>().into_iter().collect()
}

#[derive(Default, Deserialize, JsonSchema)]
pub struct NavigateInput {
    /// Environment UUID (must be authorized).
    pub env_uuid: String,
    /// Page id from mz_browser_tabs.
    pub page_id: String,
    /// Full http(s) URL.
    pub url: String,
}

#[derive(Default, Deserialize, JsonSchema)]
pub struct OpenTabInput {
    /// Environment UUID (must be authorized).
    pub env_uuid: String,
    /// Full http(s) URL.
    pub url: String,
}

#[derive(Default, Deserialize, JsonSchema)]
pub struct ClickInput {
    /// Environment UUID (must be authorized).
    pub env_uuid: String,
    /// Page id from mz_browser_tabs.
    pub page_id: String,
    /// Element id (`id`) from a fresh mz_browser_snapshot of the same page.
    pub node_id: String,
}

#[derive(Default, Deserialize, JsonSchema)]
pub struct TypeInput {
    /// Environment UUID (must be authorized).
    pub env_uuid: String,
    /// Page id from mz_browser_tabs.
    pub page_id: String,
    /// Element id of an editable field from a fresh mz_browser_snapshot. Password fields are refused unless full page access is on.
    pub node_id: String,
    /// Text to type, 1 to 2000 characters.
    pub text: String,
    /// Select and replace the existing content first.
    #[serde(default)]
    pub clear: bool,
    /// Press Enter after typing.
    #[serde(default)]
    pub submit: bool,
}

#[derive(Default, Deserialize, JsonSchema)]
pub struct PressKeyInput {
    /// Environment UUID (must be authorized).
    pub env_uuid: String,
    /// Page id from mz_browser_tabs.
    pub page_id: String,
    /// One of Enter, Tab, Escape, Backspace, Delete, ArrowUp, ArrowDown, ArrowLeft, ArrowRight,
    /// PageUp, PageDown, Home, End.
    pub key: String,
}

#[derive(Default, Deserialize, JsonSchema)]
pub struct ScrollInput {
    /// Environment UUID (must be authorized).
    pub env_uuid: String,
    /// Page id from mz_browser_tabs.
    pub page_id: String,
    /// Scroll direction: "down", "up", "top", or "bottom".
    pub direction: String,
    /// Scroll distance in pixels (1..=10000, default 600; used for "down" and "up").
    pub amount: Option<i64>,
}

#[derive(Default, Deserialize, JsonSchema)]
pub struct ReadFieldInput {
    /// Environment UUID (must be authorized).
    pub env_uuid: String,
    /// Page id from mz_browser_tabs.
    pub page_id: String,
    /// Element id of an input or password field from a fresh mz_browser_snapshot.
    pub node_id: String,
}

#[derive(Default, Deserialize, JsonSchema)]
pub struct FillBoundAccountInput {
    /// Environment UUID (must be authorized).
    pub env_uuid: String,
    /// Page id from mz_browser_tabs.
    pub page_id: String,
    /// Snapshot node id of the username/email field (optional).
    #[serde(default)]
    pub username_node_id: Option<String>,
    /// Snapshot node id of the password field (optional).
    #[serde(default)]
    pub password_node_id: Option<String>,
    /// 0-based index among bound accounts when an environment has multiple (default 0).
    #[serde(default)]
    pub account_index: Option<usize>,
    /// Optional substring to match against platform_url or platform_name.
    #[serde(default)]
    pub platform_hint: Option<String>,
    /// Clear existing input before filling (default true).
    #[serde(default)]
    pub clear: Option<bool>,
    /// Press Enter after filling (default false).
    #[serde(default)]
    pub submit: bool,
}

macro_rules! act_tool {
    ($tool:ty, $param:ty, $name:literal, $description:literal) => {
        impl ToolBase for $tool {
            type Parameter = $param;
            type Output = ReadOutput;
            type Error = McpToolError;
            fn name() -> Cow<'static, str> {
                $name.into()
            }
            fn description() -> Option<Cow<'static, str>> {
                Some($description.into())
            }
        }
    };
}

act_tool!(
    Navigate,
    NavigateInput,
    "mz_browser_navigate",
    "Navigate an authorized page to an http(s) URL. Only http(s) pages can be navigated to."
);
act_tool!(
    OpenTab,
    OpenTabInput,
    "mz_browser_open_tab",
    "Open a new http(s) tab in an authorized running environment. Returns the new page id."
);
act_tool!(
    Click,
    ClickInput,
    "mz_browser_click",
    "Click an element of an authorized page by its snapshot id. Take a fresh mz_browser_snapshot first; ids can change."
);
act_tool!(
    Type,
    TypeInput,
    "mz_browser_type",
    "Type text into an editable field of an authorized page by its snapshot id. Password fields are refused unless full page access is on. Treat anything you type as visible to the site."
);
act_tool!(
    PressKey,
    PressKeyInput,
    "mz_browser_press_key",
    "Press one allowed key (Enter, Tab, Escape, arrows, paging keys, Backspace, Delete) in an authorized page."
);
act_tool!(
    Scroll,
    ScrollInput,
    "mz_browser_scroll",
    "Scroll an authorized page ('down', 'up', 'top', or 'bottom') to reveal lazy-loaded content."
);

act_tool!(
    FillBoundAccount,
    FillBoundAccountInput,
    "mz_browser_fill_bound_account",
    "Fill an authorized environment's bound platform account credentials directly into the page's username and/or password fields without exposing plaintext passwords to the caller."
);

act_tool!(
    ReadField,
    ReadFieldInput,
    "mz_browser_read_field",
    "Read the real current value of an input or password field by its snapshot id. Only available with full page access; the result is secret data."
);

impl AsyncTool<McpServer> for FillBoundAccount {
    async fn invoke(service: &McpServer, i: Self::Parameter) -> Result<ReadOutput, McpToolError> {
        if i.page_id.is_empty() || i.page_id.len() > 128 {
            return Err(McpToolError::invalid_params("Invalid page_id"));
        }
        let username_node = i.username_node_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let password_node = i.password_node_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
        if username_node.is_none() && password_node.is_none() {
            return Err(McpToolError::invalid_params(
                "At least one of username_node_id or password_node_id must be provided",
            ));
        }
        if let Some(id) = username_node {
            check_ids(&i.page_id, id)?;
        }
        if let Some(id) = password_node {
            check_ids(&i.page_id, id)?;
        }
        let data = browser::fill_bound_account(
            service,
            &i.env_uuid,
            &i.page_id,
            username_node,
            password_node,
            i.account_index,
            i.platform_hint.as_deref(),
            i.clear.unwrap_or(true),
            i.submit,
        )
        .await?;
        Ok(ReadOutput { data })
    }
}

impl AsyncTool<McpServer> for ReadField {
    async fn invoke(service: &McpServer, i: Self::Parameter) -> Result<ReadOutput, McpToolError> {
        check_ids(&i.page_id, &i.node_id)?;
        let data = browser::act(
            service,
            &i.env_uuid,
            ActOp::ReadField { page_id: &i.page_id, node_id: &i.node_id },
        )
        .await?;
        Ok(ReadOutput { data })
    }
}

impl AsyncTool<McpServer> for Scroll {
    async fn invoke(service: &McpServer, i: Self::Parameter) -> Result<ReadOutput, McpToolError> {
        if i.page_id.is_empty() || i.page_id.len() > 128 {
            return Err(McpToolError::invalid_params("Invalid page_id"));
        }
        let amount = i.amount.unwrap_or(600);
        let data = browser::act(
            service,
            &i.env_uuid,
            ActOp::Scroll {
                page_id: &i.page_id,
                direction: &i.direction,
                amount,
            },
        )
        .await?;
        Ok(ReadOutput { data })
    }
}

impl AsyncTool<McpServer> for Navigate {
    async fn invoke(service: &McpServer, i: Self::Parameter) -> Result<ReadOutput, McpToolError> {
        let data = browser::act(
            service,
            &i.env_uuid,
            ActOp::Navigate { page_id: &i.page_id, url: &i.url },
        )
        .await?;
        Ok(ReadOutput { data })
    }
}

impl AsyncTool<McpServer> for OpenTab {
    async fn invoke(service: &McpServer, i: Self::Parameter) -> Result<ReadOutput, McpToolError> {
        let data = browser::act(service, &i.env_uuid, ActOp::OpenTab { url: &i.url }).await?;
        Ok(ReadOutput { data })
    }
}

impl AsyncTool<McpServer> for Click {
    async fn invoke(service: &McpServer, i: Self::Parameter) -> Result<ReadOutput, McpToolError> {
        check_ids(&i.page_id, &i.node_id)?;
        let data = browser::act(
            service,
            &i.env_uuid,
            ActOp::Click { page_id: &i.page_id, node_id: &i.node_id },
        )
        .await?;
        Ok(ReadOutput { data })
    }
}

impl AsyncTool<McpServer> for Type {
    async fn invoke(service: &McpServer, i: Self::Parameter) -> Result<ReadOutput, McpToolError> {
        check_ids(&i.page_id, &i.node_id)?;
        let data = browser::act(
            service,
            &i.env_uuid,
            ActOp::Type {
                page_id: &i.page_id,
                node_id: &i.node_id,
                text: &i.text,
                clear: i.clear,
                submit: i.submit,
            },
        )
        .await?;
        Ok(ReadOutput { data })
    }
}

impl AsyncTool<McpServer> for PressKey {
    async fn invoke(service: &McpServer, i: Self::Parameter) -> Result<ReadOutput, McpToolError> {
        check_ids(&i.page_id, "0")?;
        let data = browser::act(
            service,
            &i.env_uuid,
            ActOp::PressKey { page_id: &i.page_id, key: &i.key },
        )
        .await?;
        Ok(ReadOutput { data })
    }
}

fn check_ids(page_id: &str, node_id: &str) -> Result<(), McpToolError> {
    if page_id.is_empty() || page_id.len() > 128 || node_id.is_empty() || node_id.len() > 128 {
        return Err(McpToolError::invalid_params("Invalid page_id or node_id"));
    }
    Ok(())
}
