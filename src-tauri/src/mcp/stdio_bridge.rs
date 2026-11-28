//! Stdio ↔ Streamable HTTP MCP 桥接器：
//! 让只支持本地命令（Stdio）的客户端（如 Claude Desktop、部分 Cursor/Cherry Studio 配置）
//! 通过 `mz-browser.exe --mcp-stdio --url http://127.0.0.1:37110/mcp --token <TOKEN>` 直接接入。
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StdioBridgeArgs {
    pub url: String,
    pub token: String,
}

pub fn parse_args<I, S>(args: I) -> Result<Option<StdioBridgeArgs>, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut enabled = false;
    let mut url = std::env::var("MZ_MCP_URL").ok().filter(|s| !s.trim().is_empty());
    let mut token = std::env::var("MZ_MCP_TOKEN").ok().filter(|s| !s.trim().is_empty());

    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        match arg.as_ref() {
            "--mcp-stdio" => enabled = true,
            "--url" => {
                url = iter.next().map(|v| v.as_ref().trim().to_string());
            }
            "--token" => {
                token = iter.next().map(|v| v.as_ref().trim().to_string());
            }
            _ => {}
        }
    }

    if !enabled {
        return Ok(None);
    }

    let url = url.filter(|s| !s.is_empty()).unwrap_or_else(|| "http://127.0.0.1:37110/mcp".to_string());
    let token = token.filter(|s| !s.is_empty()).ok_or_else(|| {
        "Missing MCP token: pass --token <TOKEN> or set MZ_MCP_TOKEN".to_string()
    })?;

    Ok(Some(StdioBridgeArgs { url, token }))
}

/// 从 Streamable HTTP 的 SSE 响应文本中提取所有 JSON-RPC `data:` 事件行。
pub fn extract_sse_json_lines(sse_body: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current_data = Vec::new();

    for raw_line in sse_body.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            if !current_data.is_empty() {
                let joined = current_data.join("\n");
                let trimmed = joined.trim();
                if !trimmed.is_empty() && serde_json::from_str::<Value>(trimmed).is_ok() {
                    if let Ok(compact) = serde_json::from_str::<Value>(trimmed).and_then(|v| serde_json::to_string(&v)) {
                        out.push(compact);
                    }
                }
                current_data.clear();
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("data:") {
            current_data.push(rest.trim_start().to_string());
        }
    }

    if !current_data.is_empty() {
        let joined = current_data.join("\n");
        let trimmed = joined.trim();
        if !trimmed.is_empty() {
            if let Ok(compact) = serde_json::from_str::<Value>(trimmed).and_then(|v| serde_json::to_string(&v)) {
                out.push(compact);
            }
        }
    }

    out
}

fn jsonrpc_error_line(request_line: &str, message: &str) -> Option<String> {
    let req: Value = serde_json::from_str(request_line).ok()?;
    let id = req.get("id")?.clone();
    if id.is_null() {
        return None;
    }
    Some(
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": -32000,
                "message": message,
            }
        })
        .to_string(),
    )
}

pub async fn run_stdio_bridge(cfg: StdioBridgeArgs) -> Result<(), Box<dyn std::error::Error>> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(60))
        .build()?;

    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut stdout = tokio::io::stdout();
    let mut session_id: Option<String> = None;

    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let mut req = client
            .post(&cfg.url)
            .bearer_auth(&cfg.token)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream");
        if let Some(sid) = session_id.as_deref() {
            req = req.header("mcp-session-id", sid);
        }

        let resp = match req.body(trimmed.to_string()).send().await {
            Ok(resp) => resp,
            Err(err) => {
                if let Some(err_json) = jsonrpc_error_line(trimmed, &format!("MZ-Browser MCP unreachable: {err}")) {
                    stdout.write_all(err_json.as_bytes()).await?;
                    stdout.write_all(b"\n").await?;
                    stdout.flush().await?;
                }
                continue;
            }
        };

        if let Some(sid) = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            session_id = Some(sid.to_string());
        }

        let status = resp.status();
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        let body = resp.text().await.unwrap_or_default();

        if !status.is_success() {
            if let Some(err_json) = jsonrpc_error_line(trimmed, &format!("HTTP {status}: {}", body.trim())) {
                stdout.write_all(err_json.as_bytes()).await?;
                stdout.write_all(b"\n").await?;
                stdout.flush().await?;
            }
            continue;
        }

        if body.trim().is_empty() {
            continue;
        }

        if content_type.contains("text/event-stream") {
            for json_line in extract_sse_json_lines(&body) {
                stdout.write_all(json_line.as_bytes()).await?;
                stdout.write_all(b"\n").await?;
            }
            stdout.flush().await?;
        } else if let Ok(val) = serde_json::from_str::<Value>(&body) {
            let compact = serde_json::to_string(&val)?;
            stdout.write_all(compact.as_bytes()).await?;
            stdout.write_all(b"\n").await?;
            stdout.flush().await?;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_args_extracts_url_and_token() {
        assert_eq!(parse_args(["--other"]).unwrap(), None);
        let parsed = parse_args([
            "--mcp-stdio",
            "--url",
            "http://127.0.0.1:37110/mcp",
            "--token",
            "tok_123",
        ])
        .unwrap()
        .unwrap();
        assert_eq!(parsed.url, "http://127.0.0.1:37110/mcp");
        assert_eq!(parsed.token, "tok_123");
    }

    #[test]
    fn extract_sse_json_lines_parses_events() {
        let sse = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"ok\":true}}\n\nevent: ping\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"ping\"}\n\n";
        let lines = extract_sse_json_lines(sse);
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("\"id\":1"));
        assert!(lines[1].contains("\"method\":\"ping\""));
    }
}
