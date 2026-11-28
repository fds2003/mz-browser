//! 内核服务相关类型定义

use crate::domain::environment::EnvironmentStatus;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserProxyAuthPayload {
    pub username: String,
    pub password: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserProxyConfigPayload {
    pub mode: String,
    pub server: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bypass_list: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth: Option<std::collections::HashMap<String, BrowserProxyAuthPayload>>,
}

/// 内核准备状态事件 payload（前端监听 kernel-prepare-status）
#[derive(Debug, Clone, Serialize)]
pub struct KernelPrepareStatusPayload {
    pub env_uuid: Option<String>,
    pub kernel_value: String,
    pub status: EnvironmentStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// 下载进度 0–100，仅 status=downloading 时有效
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress_percent: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub downloaded: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,
}

pub type KernelStatusEmitter = Arc<dyn Fn(KernelPrepareStatusPayload) + Send + Sync>;

/// 代理配置结构体
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ProxyConfig {
    pub host: String,
    pub port: u16,
    pub proxy_type: String,
    pub username: Option<String>,
    pub password: Option<crate::infrastructure::proxy::types::ProxyPassword>,
}

impl ProxyConfig {
    /// 构建 Chromium 代理参数
    pub fn to_proxy_arg(&self) -> String {
        let scheme = match self.proxy_type.to_lowercase().as_str() {
            "socks5" => "socks5",
            "https" => "https",
            _ => "http",
        };
        format!("--proxy-server={}://{}:{}", scheme, self.host, self.port)
    }

    /// 兼容旧调用链。
    pub fn decrypt_password(self) -> Result<Self, String> {
        Ok(self)
    }

    /// 转换为 infrastructure 层的 ProxyConfig
    pub fn to_infrastructure_proxy_config(
        &self,
    ) -> crate::infrastructure::proxy::types::ProxyConfig {
        use crate::infrastructure::proxy::types::ProxyType;

        let proxy_type = match self.proxy_type.to_lowercase().as_str() {
            "socks5" => ProxyType::Socks5,
            "https" => ProxyType::Https,
            _ => ProxyType::Http,
        };

        crate::infrastructure::proxy::types::ProxyConfig {
            proxy_type,
            host: self.host.clone(),
            port: self.port,
            username: self.username.clone(),
            password: self.password.clone(),
        }
    }

    pub fn to_browser_proxy_config(&self) -> BrowserProxyConfigPayload {
        let scheme = match self.proxy_type.to_lowercase().as_str() {
            "socks5" => "socks5",
            "https" => "https",
            _ => "http",
        };
        let endpoint = format!("{}://{}:{}", scheme, self.host, self.port);

        let auth = match (&self.username, &self.password) {
            (Some(username), Some(password)) => Some(std::collections::HashMap::from([(
                endpoint.clone(),
                BrowserProxyAuthPayload {
                    username: username.clone(),
                    password: password.value.clone(),
                },
            )])),
            _ => None,
        };

        BrowserProxyConfigPayload {
            mode: "fixed_servers".to_string(),
            server: endpoint,
            bypass_list: None,
            auth,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CookieGroup {
    pub site: String,
    pub cookie_text: String,
}

/// 常量定义
pub const EVENT_KERNEL_PREPARE_STATUS: &str = "kernel-prepare-status";
/// 核心 DLL 签名覆盖的字节数。这里取整个文件：只哈希开头 10 MiB 时，只改了 Blink 等后面部分代码的重编译
/// 会得到同一个签名，已安装的旧内核会被当成最新版而不重新下载。
pub const SIGNATURE_HASH_SIZE: u64 = u64::MAX;
/// 第一版内核目录里的签名只哈希了 chrome.dll 开头 10 MiB。这些值还留在数据库、用户自维护的目录和
/// compatible_signatures 里，校验时要能认出来，否则这些内核再也装不上。
pub const LEGACY_SIGNATURE_HASH_SIZE: u64 = 10 * 1024 * 1024;
pub const TIMEZONE_DETECTION_TIMEOUT_SECS: u64 = 10;

/// 批量启动请求
#[derive(Debug, Deserialize)]
pub struct BatchLaunchRequest {
    pub exe_path: String,
    #[serde(default)]
    pub engine: crate::domain::environment::KernelEngine,
    pub env_uuid: String,
    pub cache_path: String,
    pub cookies: Option<Vec<CookieGroup>>,
    pub urls: Option<Vec<String>>,
    pub proxy: Option<ProxyConfig>,
    pub fingerprint_config: Option<crate::infrastructure::runtime::FingerprintConfig>,
    pub accounts: Option<Vec<AccountInfo>>,
    pub extensions: Option<Vec<ExtensionInfo>>,
    /// 解析内核的同时做好的出口检测结果（不需要检测时为 None）
    #[serde(skip)]
    pub exit_probe: Option<super::network_fingerprint::ExitProbe>,
}

/// 账号信息（来自后端，密码为明文）
#[derive(Debug, Clone, Deserialize)]
pub struct AccountInfo {
    pub account: String,
    pub password: String,
    pub platform_url: String,
    pub platform_name: Option<String>,
}

/// 扩展信息（来自后端）
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ExtensionInfo {
    pub extension_id: String,
    pub name: String,
    pub version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub download_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub managed_crx_path: Option<String>,
    pub hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon_url: Option<String>,
}

/// 批量启动结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchLaunchResult {
    pub env_uuid: String,
    pub success: bool,
    pub error: Option<String>,
}

/// Environment-scoped CDP endpoint metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CdpEndpointResponse {
    pub env_uuid: String,
    pub host: String,
    pub port: u16,
    pub version_url: String,
    pub list_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub browser_ws_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpaTabInfo {
    pub position: u32,
    pub title: String,
    pub url: String,
    pub active: bool,
    pub target_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpaTabsSnapshot {
    pub tabs: Vec<RpaTabInfo>,
    pub active_position: Option<u32>,
    pub total: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpaTabSelection {
    pub position: u32,
    pub target_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpaTabCloseResult {
    pub closed_position: u32,
    pub active_position: u32,
    pub target_id: String,
}
