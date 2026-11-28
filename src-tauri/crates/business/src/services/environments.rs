use std::collections::HashMap;
use url::Url;
use uuid::Uuid;

use crate::dto::{
    EnvironmentConfigDto, EnvironmentCookieDto, EnvironmentCookieGroupDto, EnvironmentDto,
    EnvironmentUrlDto, GroupSummaryDto, PlatformAccountDto, ProxySummaryDto, TagDto,
};
use crate::entitys::{
    AddEnvironmentCookieRequest, AddEnvironmentUrlRequest, AssignTagsRequest,
    BatchAssignTagRequest, BatchCreateEnvironmentRequest, BatchMoveToGroupRequest,
    BatchRemoveTagsRequest, CookieGroupInput, CookieInput, CreateEnvironmentRequest,
    ListEnvironmentsRequest, MoveToGroupRequest, SetEnvironmentProxyRequest,
    UpdateEnvironmentRequest, UrlInput,
};
use crate::models;
use crate::services::accounts;
use crate::svc_ctx::SvcCtx;

// ============ Environments ============

fn window_info_with_kernel_id(
    window_info: &serde_json::Value,
    kernel: &crate::services::browser_kernels::BrowserKernelVersion,
) -> serde_json::Value {
    let mut window_info = window_info.clone();
    if let Some(object) = window_info.as_object_mut() {
        object.insert(
            "kernel_id".to_string(),
            serde_json::Value::String(kernel.kernel_id.clone()),
        );
        object.insert(
            "kernel".to_string(),
            serde_json::Value::String(kernel.resource_name.clone()),
        );
        // Client Hints 的完整版本号在这里定下来（创建、修改、批量和模板创建都经过这里）：
        // 已有且和内核同主版本就不动，换了主版本才重新挑；Firefox 内核不用它
        if kernel.type_code == "MZ_KERNEL_CHROMIUM" {
            if let Some(major) = crate::services::chrome_releases::major_of(&kernel.version) {
                crate::services::chrome_releases::ensure_full_version(object, major);
            }
        } else {
            object.remove(crate::services::chrome_releases::FULL_VERSION_KEY);
        }
    }
    window_info
}

/// 请求里没有 Client Hints 版本号时，从已存的配置里补上（之后由 window_info_with_kernel_id 核对主版本）
async fn carry_over_full_version(
    pool: &crate::database::DbPool,
    env_uuid: Uuid,
    window_info: &mut serde_json::Value,
) {
    let key = crate::services::chrome_releases::FULL_VERSION_KEY;
    let Some(object) = window_info.as_object_mut() else { return };
    if object.get(key).and_then(serde_json::Value::as_str).is_some() {
        return;
    }
    let stored = models::fetch_environment_config(pool, env_uuid)
        .await
        .ok()
        .flatten()
        .and_then(|config| config.window_info.get(key).and_then(serde_json::Value::as_str).map(str::to_string));
    if let Some(version) = stored {
        object.insert(key.to_string(), serde_json::Value::String(version));
    }
}

/// 创建环境
pub async fn create_environment_service(
    svc_ctx: &SvcCtx,
    payload: &CreateEnvironmentRequest,
) -> Result<Uuid, String> {
    create_environment_with(svc_ctx, payload, None, false).await
}

/// `uuid`：沿用的环境 ID（导入备份时），`keep_full_version`：保留配置里的 Client Hints 完整版本号。
/// 导入备份前已经确认具体内核在本机存在（见 environment_transfer::check_import_request）
pub(crate) async fn create_environment_with(
    svc_ctx: &SvcCtx,
    payload: &CreateEnvironmentRequest,
    uuid: Option<Uuid>,
    keep_full_version: bool,
) -> Result<Uuid, String> {
    let selected_kernel = crate::services::browser_kernels::resolve_requested_kernel(
        &svc_ctx.db,
        &payload.config.window_info,
        true,
    )
    .await?;
    let mut tx = svc_ctx.db.begin().await.map_err(|e| e.to_string())?;
    let env_uuid =
        create_environment_with_tx(&mut tx, &selected_kernel, payload, uuid, keep_full_version)
            .await?;
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(env_uuid)
}

async fn create_environment_with_tx(
    tx: &mut sqlx::Transaction<'_, crate::database::Db>,
    selected_kernel: &crate::services::browser_kernels::BrowserKernelVersion,
    payload: &CreateEnvironmentRequest,
    uuid: Option<Uuid>,
    keep_full_version: bool,
) -> Result<Uuid, String> {
    // 新环境总是自己挑一个 Client Hints 版本号：从模板或别的环境带过来的不沿用，免得多个环境撞同一个。
    // 恢复备份时保留原来的（换了主版本时 window_info_with_kernel_id 仍会重新挑）
    let mut requested_window_info = payload.config.window_info.clone();
    if !keep_full_version {
        if let Some(object) = requested_window_info.as_object_mut() {
            object.remove(crate::services::chrome_releases::FULL_VERSION_KEY);
        }
    }
    let window_info = window_info_with_kernel_id(&requested_window_info, selected_kernel);

    // 提取系统信息
    let system_info = payload
        .config
        .window_info
        .get("system")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let kernel_info = Some(selected_kernel.resource_name.clone());

    // 创建环境
    let env_uuid = models::insert_environment(
        &mut **tx,
        uuid,
        &payload.name,
        payload.description.as_deref(),
        payload.group_uuid,
        payload.proxy_uuid,
        system_info.as_deref(),
        kernel_info.as_deref(),
    )
    .await
    .map_err(|e| e.to_string())?;

    // 创建环境配置
    models::upsert_environment_config(
        &mut **tx,
        env_uuid,
        &window_info,
        &payload.config.basic_settings,
        &payload.config.fingerprint_settings,
        &payload.config.device_settings,
        &payload.config.preference_settings,
        &payload.config.project_metadata,
    )
    .await
    .map_err(|e| e.to_string())?;

    crate::services::browser_kernels::bind_environment_kernel_in(
        &mut **tx,
        env_uuid,
        &selected_kernel.kernel_id,
    )
    .await?;

    replace_environment_urls(&mut **tx, env_uuid, payload.urls.as_deref()).await?;
    replace_environment_cookies(&mut **tx, env_uuid, payload.cookies.as_deref()).await?;

    // 分配标签
    if let Some(tag_uuids) = &payload.tag_uuids {
        for tag_uuid in tag_uuids {
            models::insert_environment_tag(&mut **tx, env_uuid, *tag_uuid)
                .await
                .map_err(|e| format!("关联标签失败: {}", e))?;
        }
    }

    // 关联账号
    if let Some(account_uuids) = &payload.account_uuids {
        for (idx, account_uuid) in account_uuids.iter().enumerate() {
            models::accounts::insert_environment_account(
                &mut **tx,
                env_uuid,
                *account_uuid,
                idx as i32,
            )
            .await
            .map_err(|e| format!("关联账号失败: {}", e))?;
        }
    }

    Ok(env_uuid)
}

#[derive(Debug, Clone)]
struct CookieSiteTarget {
    site_input: String,
    domain: String,
    path: String,
    secure: bool,
}

fn normalize_cookie_path(path: &str) -> String {
    if path.trim().is_empty() || path == "/" {
        "/".to_string()
    } else if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{}", path)
    }
}

fn parse_cookie_site(site: &str) -> Result<CookieSiteTarget, String> {
    let site = site.trim();
    if site.is_empty() {
        return Err("Cookie 目标网页/域名不能为空".to_string());
    }

    if let Ok(parsed) = Url::parse(site) {
        let host = parsed.host_str().ok_or_else(|| format!("无效的 Cookie 目标网页: {}", site))?;

        return Ok(CookieSiteTarget {
            site_input: site.to_string(),
            domain: host.to_string(),
            path: normalize_cookie_path(parsed.path()),
            secure: parsed.scheme().eq_ignore_ascii_case("https"),
        });
    }

    if !site.contains("://") {
        if site.starts_with('.')
            && !site.contains('/')
            && !site.chars().any(|ch| ch.is_whitespace())
        {
            return Ok(CookieSiteTarget {
                site_input: site.to_string(),
                domain: site.to_string(),
                path: "/".to_string(),
                secure: false,
            });
        }

        let candidate = format!("https://{}", site);
        if let Ok(parsed) = Url::parse(&candidate) {
            if let Some(host) = parsed.host_str() {
                return Ok(CookieSiteTarget {
                    site_input: site.to_string(),
                    domain: host.to_string(),
                    path: normalize_cookie_path(parsed.path()),
                    secure: false,
                });
            }
        }
    }

    Err(format!("无效的 Cookie 目标网页/域名: {}", site))
}

fn is_cookie_attribute(part: &str) -> bool {
    let lower = part.trim().to_lowercase();
    matches!(
        lower.as_str(),
        "secure" | "httponly" | "http-only" | "partitioned"
    ) || lower.starts_with("domain=")
        || lower.starts_with("path=")
        || lower.starts_with("expires=")
        || lower.starts_with("max-age=")
        || lower.starts_with("samesite=")
}

fn parse_cookie_name_value(part: &str) -> Result<(String, String), String> {
    let Some(eq_pos) = part.find('=') else {
        return Err(format!("无效的 Cookie 格式: {}", part));
    };

    let name = part[..eq_pos].trim();
    let value = part[eq_pos + 1..].trim();
    if name.is_empty() {
        return Err(format!("Cookie 名称不能为空: {}", part));
    }

    Ok((name.to_string(), value.to_string()))
}

fn parse_cookie_line_with_attrs(
    line: &str,
    site_target: &CookieSiteTarget,
) -> Result<CookieInput, String> {
    let parts: Vec<&str> = line
        .split(';')
        .map(|part| part.trim())
        .filter(|part| !part.is_empty())
        .collect();
    let (name, value) = parse_cookie_name_value(
        parts.first().copied().ok_or_else(|| "Cookie 内容不能为空".to_string())?,
    )?;

    let mut domain = site_target.domain.clone();
    let mut path = site_target.path.clone();
    let mut http_only = false;
    let mut secure = site_target.secure;
    let mut same_site = Some("Lax".to_string());

    for part in parts.iter().skip(1) {
        let lower = part.to_lowercase();
        if lower.starts_with("domain=") {
            domain = part[7..].trim().to_string();
        } else if lower.starts_with("path=") {
            path = normalize_cookie_path(part[5..].trim());
        } else if lower == "secure" {
            secure = true;
        } else if lower == "httponly" || lower == "http-only" {
            http_only = true;
        } else if lower.starts_with("samesite=") {
            same_site = Some(part[9..].trim().to_string());
        }
    }

    Ok(CookieInput {
        site_input: site_target.site_input.clone(),
        domain,
        name,
        value,
        path: Some(path),
        http_only: Some(http_only),
        secure: Some(secure),
        same_site,
    })
}

fn parse_cookie_group(group: &CookieGroupInput) -> Result<Vec<CookieInput>, String> {
    let site_target = parse_cookie_site(&group.site)?;
    let cookie_text = group.cookie_text.trim();
    if cookie_text.is_empty() {
        return Err("Cookie 内容不能为空".to_string());
    }

    let mut cookies = Vec::new();

    for line in cookie_text.lines().map(|line| line.trim()).filter(|line| !line.is_empty()) {
        let parts: Vec<&str> = line
            .split(';')
            .map(|part| part.trim())
            .filter(|part| !part.is_empty())
            .collect();

        if parts.is_empty() {
            continue;
        }

        let has_attr_style =
            parts.len() > 1 && parts.iter().skip(1).all(|part| is_cookie_attribute(part));
        if has_attr_style {
            cookies.push(parse_cookie_line_with_attrs(line, &site_target)?);
            continue;
        }

        for part in parts {
            let (name, value) = parse_cookie_name_value(part)?;
            cookies.push(CookieInput {
                site_input: site_target.site_input.clone(),
                domain: site_target.domain.clone(),
                name,
                value,
                path: Some(site_target.path.clone()),
                http_only: Some(false),
                secure: Some(site_target.secure),
                same_site: Some("Lax".to_string()),
            });
        }
    }

    if cookies.is_empty() {
        return Err("Cookie 内容不能为空".to_string());
    }

    Ok(cookies)
}

fn format_cookie_row(
    cookie: &EnvironmentCookieDto,
    site_target: Option<&CookieSiteTarget>,
) -> String {
    let mut parts = vec![format!("{}={}", cookie.name, cookie.value)];

    let default_domain = site_target.map(|target| target.domain.as_str()).unwrap_or("");
    let default_path = site_target.map(|target| target.path.as_str()).unwrap_or("/");
    let default_secure = site_target.map(|target| target.secure).unwrap_or(false);

    if !cookie.domain.trim().is_empty() && cookie.domain != default_domain {
        parts.push(format!("domain={}", cookie.domain));
    }

    let cookie_path = cookie.path.as_deref().unwrap_or("/");
    if cookie_path != default_path {
        parts.push(format!("path={}", cookie_path));
    }

    if cookie.secure.unwrap_or(false) != default_secure && cookie.secure.unwrap_or(false) {
        parts.push("secure".to_string());
    }

    if cookie.http_only.unwrap_or(false) {
        parts.push("httpOnly".to_string());
    }

    if let Some(same_site) = cookie
        .same_site
        .as_deref()
        .filter(|same_site| !same_site.trim().is_empty() && *same_site != "Lax")
    {
        parts.push(format!("sameSite={}", same_site));
    }

    parts.join("; ")
}

fn group_cookie_rows(cookie_rows: Vec<EnvironmentCookieDto>) -> Vec<EnvironmentCookieGroupDto> {
    let mut grouped: HashMap<String, Vec<EnvironmentCookieDto>> = HashMap::new();

    for cookie in cookie_rows {
        grouped.entry(cookie.site_input.clone()).or_default().push(cookie);
    }

    let mut items: Vec<EnvironmentCookieGroupDto> = grouped
        .into_iter()
        .map(|(site, cookies)| {
            let site_target = parse_cookie_site(&site).ok();
            let simple_only = cookies.iter().all(|cookie| {
                let default_domain =
                    site_target.as_ref().map(|target| target.domain.as_str()).unwrap_or("");
                let default_path =
                    site_target.as_ref().map(|target| target.path.as_str()).unwrap_or("/");
                let default_secure =
                    site_target.as_ref().map(|target| target.secure).unwrap_or(false);

                cookie.domain == default_domain
                    && cookie.path.as_deref().unwrap_or("/") == default_path
                    && cookie.secure.unwrap_or(false) == default_secure
                    && !cookie.http_only.unwrap_or(false)
                    && cookie
                        .same_site
                        .as_deref()
                        .map(|same_site| same_site.eq_ignore_ascii_case("lax"))
                        .unwrap_or(true)
                    && cookie.expires_at.is_none()
            });

            let parts: Vec<String> = cookies
                .iter()
                .map(|cookie| format_cookie_row(cookie, site_target.as_ref()))
                .collect();

            EnvironmentCookieGroupDto {
                site,
                cookie_text: if simple_only {
                    parts.join("; ")
                } else {
                    parts.join("\n")
                },
            }
        })
        .collect();

    items.sort_by(|left, right| left.site.cmp(&right.site));
    items
}

async fn replace_environment_urls(
    conn: &mut sqlx::SqliteConnection,
    env_uuid: Uuid,
    urls: Option<&[UrlInput]>,
) -> Result<(), String> {
    let Some(urls) = urls else {
        return Ok(());
    };

    models::clear_environment_urls(&mut *conn, env_uuid)
        .await
        .map_err(|e| format!("清空 URLs 失败: {}", e))?;

    for (idx, item) in urls.iter().enumerate() {
        let url = item.url.trim();
        if url.is_empty() {
            continue;
        }

        models::insert_environment_url(
            &mut *conn,
            env_uuid,
            url,
            item.title.as_deref(),
            item.sort_order.or(Some(idx as i32)),
        )
        .await
        .map_err(|e| format!("保存 URL 失败: {}", e))?;
    }

    Ok(())
}

async fn replace_environment_cookies(
    conn: &mut sqlx::SqliteConnection,
    env_uuid: Uuid,
    cookie_groups: Option<&[CookieGroupInput]>,
) -> Result<(), String> {
    let Some(cookie_groups) = cookie_groups else {
        return Ok(());
    };

    models::clear_environment_cookies(&mut *conn, env_uuid)
        .await
        .map_err(|e| format!("清空 Cookies 失败: {}", e))?;

    let mut parsed_cookies = Vec::new();
    for group in cookie_groups {
        let mut items = parse_cookie_group(group)?;
        parsed_cookies.append(&mut items);
    }

    if parsed_cookies.is_empty() {
        return Ok(());
    }

    models::batch_insert_environment_cookies_in(conn, env_uuid, &parsed_cookies)
        .await
        .map_err(|e| format!("保存 Cookies 失败: {}", e))?;

    Ok(())
}

/// 获取环境列表（包含完整关联数据）
pub async fn get_environments_service(
    svc_ctx: &SvcCtx,
    payload: &ListEnvironmentsRequest,
) -> Result<(Vec<crate::entitys::EnvironmentDetailResponse>, i64), String> {
    let offset = (payload.pagination.page - 1) * payload.pagination.page_size;

    let group_uuid = payload.filters.as_ref().and_then(|f| f.group_uuid);
    let status = payload.filters.as_ref().and_then(|f| f.status.as_deref());
    let keyword = payload.filters.as_ref().and_then(|f| f.keyword.as_deref());
    let tag_uuids = payload.filters.as_ref().and_then(|f| f.tag_uuids.as_deref());
    let uuids = payload.filters.as_ref().and_then(|f| f.uuids.as_deref());

    if matches!(uuids, Some([])) {
        return Ok((Vec::new(), 0));
    }

    // 2. 查询环境总数（用于分页）
    let total_count = models::fetch_environments_count(
        &svc_ctx.db,
        group_uuid,
        status,
        keyword,
        tag_uuids,
        uuids,
    )
    .await
    .map_err(|e| e.to_string())?;

    // 3. 查询环境基础列表
    let env_rows = models::fetch_environments_base(
        &svc_ctx.db,
        group_uuid,
        status,
        keyword,
        tag_uuids,
        uuids,
        offset,
        payload.pagination.page_size,
    )
    .await
    .map_err(|e| e.to_string())?;

    let filtered_env_rows = env_rows;

    // 收集关联 UUID
    let env_uuids: Vec<Uuid> = filtered_env_rows.iter().map(|e| e.uuid).collect();
    let group_uuids: Vec<Uuid> = filtered_env_rows.iter().filter_map(|e| e.group_uuid).collect();
    let proxy_uuids: Vec<Uuid> = filtered_env_rows.iter().filter_map(|e| e.proxy_uuid).collect();

    // 查询关联数据
    // 批量查询环境配置
    let mut configs_map: HashMap<Uuid, EnvironmentConfigDto> = HashMap::new();
    if !env_uuids.is_empty() {
        let config_rows = models::fetch_environment_configs_by_uuids(&svc_ctx.db, &env_uuids)
            .await
            .map_err(|e| e.to_string())?;
        for config in config_rows {
            configs_map.insert(config.environment_uuid, config);
        }
    }

    // 批量查询分组
    let group_rows = if !group_uuids.is_empty() {
        models::fetch_groups_by_uuids(&svc_ctx.db, &group_uuids)
            .await
            .map_err(|e| e.to_string())?
    } else {
        vec![]
    };
    let groups_map: HashMap<Uuid, _> = group_rows.into_iter().map(|g| (g.uuid, g)).collect();

    // 批量查询代理
    let proxy_rows = if !proxy_uuids.is_empty() {
        models::fetch_proxies_by_uuids(&svc_ctx.db, &proxy_uuids)
            .await
            .map_err(|e| e.to_string())?
    } else {
        vec![]
    };
    let proxies_map: HashMap<Uuid, _> = proxy_rows.into_iter().map(|p| (p.uuid, p)).collect();

    // 批量查询标签
    let tag_rows = if !env_uuids.is_empty() {
        models::fetch_tags_for_environments(&svc_ctx.db, &env_uuids)
            .await
            .map_err(|e| e.to_string())?
    } else {
        vec![]
    };

    // 按环境分组标签
    let mut tags_map: HashMap<Uuid, Vec<TagDto>> = HashMap::new();
    for tag_row in tag_rows {
        tags_map.entry(tag_row.environment_uuid).or_default().push(TagDto {
            id: tag_row.tag_id,
            uuid: tag_row.tag_uuid,
            name: tag_row.tag_name,
            color: tag_row.tag_color,
            sort_order: tag_row.tag_sort_order,
            environments_count: tag_row.tag_environments_count,
            created_at: tag_row.tag_created_at,
            updated_at: tag_row.tag_updated_at,
            deleted_at: tag_row.tag_deleted_at,
        });
    }

    let mut urls_map: HashMap<Uuid, Vec<EnvironmentUrlDto>> = HashMap::new();
    if !env_uuids.is_empty() {
        let url_rows = models::fetch_environment_urls_by_uuids(&svc_ctx.db, &env_uuids)
            .await
            .map_err(|e| e.to_string())?;
        for url in url_rows {
            urls_map.entry(url.environment_uuid).or_default().push(url);
        }
    }

    // 列表页不展示或使用 Cookie 明文，跳过批量查询与 DPAPI 解密（详情/启动/导出仍走独立查询）

    // 批量查询账号（消除 N+1 查询）
    let mut accounts_map: HashMap<Uuid, Vec<PlatformAccountDto>> = HashMap::new();
    if !env_uuids.is_empty() {
        let account_rows = models::accounts::fetch_environment_accounts_by_uuids(&svc_ctx.db, &env_uuids)
            .await
            .map_err(|e| e.to_string())?;
        for row in account_rows {
            accounts_map
                .entry(row.environment_uuid)
                .or_default()
                .push(row.account);
        }
    }

    // 11. 组装完整数据（使用与环境详情一致的数据结构）
    let environments: Vec<crate::entitys::EnvironmentDetailResponse> = filtered_env_rows
        .into_iter()
        .map(|row| {
            // 构建 EnvironmentDto
            let environment = EnvironmentDto {
                id: row.id,
                uuid: row.uuid,
                name: row.name,
                description: row.description,
                status: row.status,
                group_uuid: row.group_uuid,
                proxy_uuid: row.proxy_uuid,
                system_info: row.system_info,
                kernel_info: row.kernel_info,
                fingerprint_summary: row.fingerprint_summary,
                last_opened_at: row.last_opened_at,
                created_at: row.created_at,
                updated_at: row.updated_at,
                deleted_at: None,
            };

            // 分组详情
            let group = row.group_uuid.and_then(|uuid| {
                groups_map.get(&uuid).map(|g| GroupSummaryDto {
                    id: g.id,
                    uuid: g.uuid,
                    name: g.name.clone(),
                    description: g.description.clone(),
                    sort_order: g.sort_order,
                })
            });

            // 代理详情
            let proxy = row.proxy_uuid.and_then(|uuid| {
                proxies_map.get(&uuid).map(|p| ProxySummaryDto {
                    id: p.id,
                    uuid: p.uuid,
                    name: p.name.clone(),
                    host: p.host.clone(),
                    port: p.port,
                    proxy_type: p.proxy_type.clone(),
                    username: p.username.clone(),
                    password: p.password.clone(),
                    country: p.country.clone(),
                    city: p.city.clone(),
                    status: p.status.clone(),
                    latency: p.latency,
                    last_check_ip: p.last_check_ip.clone(),
                })
            });

            crate::entitys::EnvironmentDetailResponse {
                environment,
                config: configs_map.remove(&row.uuid), // 返回配置信息，用于传递给指纹浏览器内核
                cookies: Vec::new(),
                urls: urls_map.remove(&row.uuid).unwrap_or_default(),
                tags: tags_map.remove(&row.uuid).unwrap_or_default(),
                accounts: accounts_map.remove(&row.uuid).unwrap_or_default(),
                group,
                proxy,
                extensions: Vec::new(),
            }
        })
        .collect();

    // 返回过滤后的环境列表和数据库总数（用于分页显示）
    // 注意：total 是数据库中符合条件的总数，不考虑权限过滤
    Ok((environments, total_count))
}

/// 获取环境详情
pub async fn get_environment_service(
    svc_ctx: &SvcCtx,
    env_uuid: Uuid,
) -> Result<EnvironmentDto, String> {
    let environment = models::fetch_environment_by_uuid(&svc_ctx.db, env_uuid)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "环境不存在".to_string())?;

    Ok(environment)
}

/// 获取环境配置
pub async fn get_environment_config_service(
    svc_ctx: &SvcCtx,
    env_uuid: Uuid,
) -> Result<EnvironmentConfigDto, String> {
    models::fetch_environment_config(&svc_ctx.db, env_uuid)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "环境配置不存在".to_string())
}

/// 获取环境的标签
pub async fn get_environment_tags_service(
    svc_ctx: &SvcCtx,
    env_uuid: Uuid,
) -> Result<Vec<TagDto>, String> {
    models::fetch_environment_tags(&svc_ctx.db, env_uuid)
        .await
        .map_err(|e| e.to_string())
}

/// 获取环境详情（包含完整关联数据）
pub async fn get_environment_detail_service(
    svc_ctx: &SvcCtx,
    env_uuid: Uuid,
) -> Result<crate::entitys::EnvironmentDetailResponse, String> {
    let environment = get_environment_service(svc_ctx, env_uuid).await?;

    let config = get_environment_config_service(svc_ctx, env_uuid).await.ok();
    let cookies = get_environment_cookies_service(svc_ctx, env_uuid).await.unwrap_or_default();
    let urls = get_environment_urls_service(svc_ctx, env_uuid).await.unwrap_or_default();

    let tags = get_environment_tags_service(svc_ctx, env_uuid).await?;

    let accounts = accounts::get_environment_accounts_service(svc_ctx, env_uuid)
        .await
        .unwrap_or_default();

    // 获取分组信息
    let group = if let Some(group_uuid) = environment.group_uuid {
        get_group_summary_service(svc_ctx, group_uuid).await.ok()
    } else {
        None
    };

    // 获取代理信息
    let proxy = if let Some(proxy_uuid) = environment.proxy_uuid {
        get_proxy_summary_service(svc_ctx, proxy_uuid).await.ok()
    } else {
        None
    };

    Ok(crate::entitys::EnvironmentDetailResponse {
        environment,
        config,
        cookies,
        urls,
        tags,
        accounts,
        group,
        proxy,
        extensions: Vec::new(),
    })
}

/// 获取分组摘要信息
pub async fn get_group_summary_service(
    svc_ctx: &SvcCtx,
    group_uuid: Uuid,
) -> Result<crate::dto::GroupSummaryDto, String> {
    let group = models::fetch_group_by_uuid(&svc_ctx.db, group_uuid)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "分组不存在".to_string())?;

    Ok(crate::dto::GroupSummaryDto {
        id: group.id,
        uuid: group.uuid,
        name: group.name,
        description: group.description,
        sort_order: group.sort_order,
    })
}

/// 获取代理摘要信息
pub async fn get_proxy_summary_service(
    svc_ctx: &SvcCtx,
    proxy_uuid: Uuid,
) -> Result<crate::dto::ProxySummaryDto, String> {
    let proxy = crate::models::proxies::fetch_proxy_by_uuid(&svc_ctx.db, proxy_uuid)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "代理不存在".to_string())?;

    Ok(crate::dto::ProxySummaryDto {
        id: proxy.id,
        uuid: proxy.uuid,
        name: proxy.name,
        host: proxy.host,
        port: proxy.port,
        proxy_type: proxy.proxy_type,
        username: proxy.username,
        password: proxy.password,
        country: proxy.country,
        city: proxy.city,
        status: proxy.status,
        latency: proxy.latency,
        last_check_ip: proxy.last_check_ip,
    })
}

/// 更新环境
pub async fn update_environment_service(
    svc_ctx: &SvcCtx,
    payload: &UpdateEnvironmentRequest,
) -> Result<(), String> {
    // 确认环境存在
    models::fetch_environment_by_uuid(&svc_ctx.db, payload.uuid)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "环境不存在".to_string())?;

    // 在开启写事务之前完成所有只读查询，避免连接池单连接时死锁并缩短写锁持有时间
    let resolved_config = if let Some(config) = &payload.config {
        let selected_kernel = if config
            .window_info
            .get("kernel_id")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|value| !value.trim().is_empty())
        {
            crate::services::browser_kernels::resolve_requested_kernel(
                &svc_ctx.db,
                &config.window_info,
                false,
            )
            .await?
        } else if let Some(bound) =
            crate::services::browser_kernels::get_environment_kernel(&svc_ctx.db, payload.uuid)
                .await?
        {
            bound
        } else {
            crate::services::browser_kernels::resolve_requested_kernel(
                &svc_ctx.db,
                &config.window_info,
                false,
            )
            .await?
        };
        // 编辑表单不一定带回 Client Hints 版本号；沿用已存的，免得每次保存都换一个
        let mut requested_window_info = config.window_info.clone();
        carry_over_full_version(&svc_ctx.db, payload.uuid, &mut requested_window_info).await;
        let window_info = window_info_with_kernel_id(&requested_window_info, &selected_kernel);
        Some((config, selected_kernel, window_info))
    } else {
        None
    };

    let mut tx = svc_ctx.db.begin().await.map_err(|e| e.to_string())?;

    models::update_environment(
        &mut *tx,
        payload.uuid,
        payload.name.as_deref(),
        payload.description.as_deref(),
        payload.group_uuid,
    )
    .await
    .map_err(|e| e.to_string())?;

    // 更新配置
    if let Some((config, selected_kernel, window_info)) = resolved_config {
        models::upsert_environment_config(
            &mut *tx,
            payload.uuid,
            &window_info,
            &config.basic_settings,
            &config.fingerprint_settings,
            &config.device_settings,
            &config.preference_settings,
            &config.project_metadata,
        )
        .await
        .map_err(|e| e.to_string())?;
        crate::services::browser_kernels::bind_environment_kernel_in(
            &mut *tx,
            payload.uuid,
            &selected_kernel.kernel_id,
        )
        .await?;
        models::update_environment_kernel_info(
            &mut *tx,
            payload.uuid,
            &selected_kernel.resource_name,
        )
        .await
        .map_err(|error| error.to_string())?;
    }

    replace_environment_urls(&mut *tx, payload.uuid, payload.urls.as_deref()).await?;
    replace_environment_cookies(&mut *tx, payload.uuid, payload.cookies.as_deref()).await?;

    tx.commit().await.map_err(|e| e.to_string())?;

    Ok(())
}

/// 设置环境代理
pub async fn set_environment_proxy_service(
    svc_ctx: &SvcCtx,
    payload: &SetEnvironmentProxyRequest,
) -> Result<(), String> {
    models::update_environment_proxy(&svc_ctx.db, payload.uuid, payload.proxy_uuid)
        .await
        .map_err(|e| e.to_string())
}

/// 分配标签
pub async fn assign_tags_service(
    svc_ctx: &SvcCtx,
    payload: &AssignTagsRequest,
) -> Result<(), String> {
    for tag_uuid in &payload.tag_uuids {
        models::insert_environment_tag(&svc_ctx.db, payload.uuid, *tag_uuid)
            .await
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// 移除标签
pub async fn remove_tag_service(
    svc_ctx: &SvcCtx,
    env_uuid: Uuid,
    tag_uuid: Uuid,
) -> Result<(), String> {
    models::remove_environment_tag(&svc_ctx.db, env_uuid, tag_uuid)
        .await
        .map_err(|e| e.to_string())
}

/// 移动到分组
pub async fn move_to_group_service(
    svc_ctx: &SvcCtx,
    payload: &MoveToGroupRequest,
) -> Result<(), String> {
    models::update_environment(&svc_ctx.db, payload.uuid, None, None, payload.group_uuid)
        .await
        .map_err(|e| e.to_string())
}

/// 批量移动到分组
pub async fn batch_move_to_group_service(
    svc_ctx: &SvcCtx,
    payload: &BatchMoveToGroupRequest,
) -> Result<(), String> {
    for env_uuid in &payload.env_uuids {
        models::update_environment(&svc_ctx.db, *env_uuid, None, None, Some(payload.group_uuid))
            .await
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// 批量分配标签
pub async fn batch_assign_tags_service(
    svc_ctx: &SvcCtx,
    payload: &BatchAssignTagRequest,
) -> Result<(), String> {
    for env_uuid in &payload.env_uuids {
        models::insert_environment_tag(&svc_ctx.db, *env_uuid, payload.tag_uuid)
            .await
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// 批量移除标签
pub async fn batch_remove_tags_service(
    svc_ctx: &SvcCtx,
    payload: &BatchRemoveTagsRequest,
) -> Result<(), String> {
    if let Some(tag_uuid) = payload.tag_uuid {
        // 移除指定的标签
        for env_uuid in &payload.env_uuids {
            models::remove_environment_tag(&svc_ctx.db, *env_uuid, tag_uuid)
                .await
                .map_err(|e| e.to_string())?;
        }
    } else {
        // 移除所有标签
        for env_uuid in &payload.env_uuids {
            models::clear_environment_tags(&svc_ctx.db, *env_uuid)
                .await
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// 删除环境
pub async fn delete_environment_service(
    svc_ctx: &SvcCtx,
    env_uuid: Uuid,
) -> Result<(), String> {
    // 确认环境存在，再放进回收站
    models::fetch_environment_by_uuid(&svc_ctx.db, env_uuid)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "环境不存在".to_string())?;

    models::delete_environment(&svc_ctx.db, env_uuid)
        .await
        .map_err(|e| e.to_string())
}

/// 批量删除环境
pub async fn batch_delete_environments_service(
    svc_ctx: &SvcCtx,
    env_uuids: &[Uuid],
) -> Result<u64, String> {
    models::batch_delete_environments(&svc_ctx.db, env_uuids)
        .await
        .map_err(|e| e.to_string())
}

// ============ Recycle Bin ============

/// 查询回收站环境列表
pub async fn get_recycle_bin_environments_service(
    svc_ctx: &SvcCtx,
    payload: &ListEnvironmentsRequest,
) -> Result<(Vec<crate::entitys::EnvironmentDetailResponse>, i64), String> {
    // 1. 提取过滤参数
    let group_uuid = payload.filters.as_ref().and_then(|f| f.group_uuid);
    let keyword = payload.filters.as_ref().and_then(|f| f.keyword.as_deref());

    // 2. 计算分页参数
    let page = payload.pagination.page;
    let page_size = payload.pagination.page_size;
    let offset = (page - 1) * page_size;
    let limit = page_size;

    // 3. 查询回收站环境总数
    let total_count = models::fetch_deleted_environments_count(&svc_ctx.db, group_uuid, keyword)
    .await
    .map_err(|e| e.to_string())?;

    // 4. 查询回收站环境基础列表
    let env_rows = models::fetch_deleted_environments_base(
        &svc_ctx.db,
        group_uuid,
        keyword,
        offset,
        limit,
    )
    .await
    .map_err(|e| e.to_string())?;

    if env_rows.is_empty() {
        return Ok((vec![], total_count));
    }

    // 5. 获取所有环境的 UUID
    let env_uuids: Vec<Uuid> = env_rows.iter().map(|e| e.uuid).collect();
    let group_uuids: Vec<Uuid> = env_rows.iter().filter_map(|e| e.group_uuid).collect();
    let proxy_uuids: Vec<Uuid> = env_rows.iter().filter_map(|e| e.proxy_uuid).collect();

    // 6. 批量查询分组信息
    let group_rows = if !group_uuids.is_empty() {
        models::fetch_groups_by_uuids(&svc_ctx.db, &group_uuids)
            .await
            .map_err(|e| e.to_string())?
    } else {
        vec![]
    };
    let group_map: HashMap<Uuid, GroupSummaryDto> = group_rows
        .into_iter()
        .map(|g| {
            (
                g.uuid,
                GroupSummaryDto {
                    id: g.id,
                    uuid: g.uuid,
                    name: g.name,
                    description: g.description,
                    sort_order: g.sort_order,
                },
            )
        })
        .collect();

    // 7. 批量查询代理信息
    let proxy_rows = if !proxy_uuids.is_empty() {
        models::fetch_proxies_by_uuids(&svc_ctx.db, &proxy_uuids)
            .await
            .map_err(|e| e.to_string())?
    } else {
        vec![]
    };
    let proxy_map: HashMap<Uuid, ProxySummaryDto> = proxy_rows
        .into_iter()
        .map(|p| {
            (
                p.uuid,
                ProxySummaryDto {
                    id: p.id,
                    uuid: p.uuid,
                    name: p.name,
                    host: p.host,
                    port: p.port,
                    proxy_type: p.proxy_type,
                    username: p.username,
                    password: p.password,
                    country: p.country,
                    city: p.city,
                    status: p.status,
                    latency: p.latency,
                    last_check_ip: p.last_check_ip,
                },
            )
        })
        .collect();

    // 8. 批量查询标签信息
    let tag_rows = if !env_uuids.is_empty() {
        models::fetch_tags_for_environments(&svc_ctx.db, &env_uuids)
            .await
            .map_err(|e| e.to_string())?
    } else {
        vec![]
    };
    let mut env_tags_map: HashMap<Uuid, Vec<TagDto>> = HashMap::new();
    for tag_row in tag_rows {
        env_tags_map.entry(tag_row.environment_uuid).or_default().push(TagDto {
            id: tag_row.tag_id,
            uuid: tag_row.tag_uuid,
            name: tag_row.tag_name,
            color: tag_row.tag_color,
            sort_order: tag_row.tag_sort_order,
            environments_count: tag_row.tag_environments_count,
            created_at: tag_row.tag_created_at,
            updated_at: tag_row.tag_updated_at,
            deleted_at: tag_row.tag_deleted_at,
        });
    }

    let mut env_urls_map: HashMap<Uuid, Vec<EnvironmentUrlDto>> = HashMap::new();
    let url_rows = models::fetch_environment_urls_by_uuids(&svc_ctx.db, &env_uuids)
        .await
        .map_err(|e| e.to_string())?;
    for url in url_rows {
        env_urls_map.entry(url.environment_uuid).or_default().push(url);
    }

    let mut env_cookies_map: HashMap<Uuid, Vec<EnvironmentCookieGroupDto>> = HashMap::new();
    let cookie_rows = models::fetch_environment_cookies_by_uuids(&svc_ctx.db, &env_uuids)
        .await
        .map_err(|e| e.to_string())?;
    let mut grouped_cookie_rows: HashMap<Uuid, Vec<EnvironmentCookieDto>> = HashMap::new();
    for cookie in cookie_rows {
        grouped_cookie_rows.entry(cookie.environment_uuid).or_default().push(cookie);
    }
    for (environment_uuid, rows) in grouped_cookie_rows {
        env_cookies_map.insert(environment_uuid, group_cookie_rows(rows));
    }

    // 9. 批量查询账号信息
    let mut env_accounts_map: HashMap<Uuid, Vec<PlatformAccountDto>> = HashMap::new();
    for env_uuid in &env_uuids {
        let accounts = accounts::get_environment_accounts_service(svc_ctx, *env_uuid)
            .await
            .unwrap_or_default();
        if !accounts.is_empty() {
            env_accounts_map.insert(*env_uuid, accounts);
        }
    }

    // 10. 组装完整的环境信息
    let environments: Vec<crate::entitys::EnvironmentDetailResponse> = env_rows
        .into_iter()
        .map(|row| {
            let group = row.group_uuid.and_then(|gid| group_map.get(&gid).cloned());
            let proxy = row.proxy_uuid.and_then(|pid| proxy_map.get(&pid).cloned());
            let tags = env_tags_map.get(&row.uuid).cloned().unwrap_or_default();
            let accounts = env_accounts_map.get(&row.uuid).cloned().unwrap_or_default();

            crate::entitys::EnvironmentDetailResponse {
                environment: EnvironmentDto {
                    id: row.id,
                    uuid: row.uuid,
                    name: row.name,
                    description: row.description,
                    status: row.status,
                    group_uuid: row.group_uuid,
                    proxy_uuid: row.proxy_uuid,
                    system_info: row.system_info,
                    kernel_info: row.kernel_info,
                    fingerprint_summary: row.fingerprint_summary,
                    last_opened_at: row.last_opened_at,
                    created_at: row.created_at,
                    updated_at: row.updated_at,
                    deleted_at: None,
                },
                config: None,
                cookies: env_cookies_map.remove(&row.uuid).unwrap_or_default(),
                urls: env_urls_map.remove(&row.uuid).unwrap_or_default(),
                tags,
                accounts,
                group,
                proxy,
                extensions: vec![], // 回收站不需要返回扩展数据
            }
        })
        .collect();

    Ok((environments, total_count))
}

/// 恢复环境
pub async fn restore_environment_service(svc_ctx: &SvcCtx, env_uuid: Uuid) -> Result<(), String> {
    models::restore_environment(&svc_ctx.db, env_uuid)
        .await
        .map_err(|e| e.to_string())
}

/// 批量恢复环境
pub async fn batch_restore_environments_service(
    svc_ctx: &SvcCtx,
    env_uuids: &[Uuid],
) -> Result<u64, String> {
    models::batch_restore_environments(&svc_ctx.db, env_uuids)
        .await
        .map_err(|e| e.to_string())
}

/// 永久删除环境
pub async fn permanent_delete_environment_service(
    svc_ctx: &SvcCtx,
    env_uuid: Uuid,
) -> Result<(), String> {
    models::permanent_delete_environment(&svc_ctx.db, env_uuid)
        .await
        .map_err(|e| e.to_string())
}

/// 批量永久删除环境
pub async fn batch_permanent_delete_environments_service(
    svc_ctx: &SvcCtx,
    env_uuids: &[Uuid],
) -> Result<u64, String> {
    models::batch_permanent_delete_environments(&svc_ctx.db, env_uuids)
        .await
        .map_err(|e| e.to_string())
}

// ============ Environment URLs ============

/// 添加环境 URL
pub async fn add_environment_url_service(
    svc_ctx: &SvcCtx,
    payload: &AddEnvironmentUrlRequest,
) -> Result<i32, String> {
    models::insert_environment_url(
        &svc_ctx.db,
        payload.environment_uuid,
        &payload.url,
        payload.title.as_deref(),
        payload.sort_order,
    )
    .await
    .map_err(|e| e.to_string())
}

/// 获取环境的所有 URL
pub async fn get_environment_urls_service(
    svc_ctx: &SvcCtx,
    env_uuid: Uuid,
) -> Result<Vec<EnvironmentUrlDto>, String> {
    models::fetch_environment_urls(&svc_ctx.db, env_uuid)
        .await
        .map_err(|e| e.to_string())
}

/// 删除环境 URL
pub async fn delete_environment_url_service(svc_ctx: &SvcCtx, url_id: i32) -> Result<(), String> {
    models::delete_environment_url(&svc_ctx.db, url_id)
        .await
        .map_err(|e| e.to_string())
}

/// 清空环境的所有 URL
pub async fn clear_environment_urls_service(
    svc_ctx: &SvcCtx,
    env_uuid: Uuid,
) -> Result<u64, String> {
    models::clear_environment_urls(&svc_ctx.db, env_uuid)
        .await
        .map_err(|e| e.to_string())
}

// ============ Environment Cookies ============

/// 添加环境 Cookie
pub async fn add_environment_cookie_service(
    svc_ctx: &SvcCtx,
    payload: &AddEnvironmentCookieRequest,
) -> Result<i32, String> {
    let cookies = parse_cookie_group(&CookieGroupInput {
        site: payload.site.clone(),
        cookie_text: payload.cookie_text.clone(),
    })?;

    let mut last_id = 0;
    for cookie in cookies {
        last_id = models::insert_environment_cookie(
            &svc_ctx.db,
            payload.environment_uuid,
            &cookie.site_input,
            &cookie.domain,
            &cookie.name,
            &cookie.value,
            cookie.path.as_deref(),
            cookie.http_only,
            cookie.secure,
            cookie.same_site.as_deref(),
        )
        .await
        .map_err(|e| e.to_string())?;
    }

    Ok(last_id)
}

/// 获取环境的所有 Cookies
pub async fn get_environment_cookies_service(
    svc_ctx: &SvcCtx,
    env_uuid: Uuid,
) -> Result<Vec<EnvironmentCookieGroupDto>, String> {
    let rows = models::fetch_environment_cookies(&svc_ctx.db, env_uuid)
        .await
        .map_err(|e| e.to_string())?;

    Ok(group_cookie_rows(rows))
}

/// 删除环境 Cookie
pub async fn delete_environment_cookie_service(
    svc_ctx: &SvcCtx,
    cookie_id: i32,
) -> Result<(), String> {
    models::delete_environment_cookie(&svc_ctx.db, cookie_id)
        .await
        .map_err(|e| e.to_string())
}

/// 清空环境的所有 Cookies
pub async fn clear_environment_cookies_service(
    svc_ctx: &SvcCtx,
    env_uuid: Uuid,
) -> Result<u64, String> {
    models::clear_environment_cookies(&svc_ctx.db, env_uuid)
        .await
        .map_err(|e| e.to_string())
}

/// 批量创建环境
pub async fn batch_create_environments_service(
    svc_ctx: &SvcCtx,
    payload: &BatchCreateEnvironmentRequest,
) -> Result<Vec<Uuid>, String> {
    let mut prepared = Vec::with_capacity(payload.environments.len());
    for env_request in &payload.environments {
        let selected_kernel = crate::services::browser_kernels::resolve_requested_kernel(
            &svc_ctx.db,
            &env_request.config.window_info,
            true,
        )
        .await
        .map_err(|e| format!("创建环境 '{}' 失败: {}", env_request.name, e))?;
        prepared.push((env_request, selected_kernel));
    }

    let mut tx = svc_ctx.db.begin().await.map_err(|e| e.to_string())?;
    let mut created_uuids = Vec::with_capacity(prepared.len());

    for (env_request, selected_kernel) in prepared {
        let env_uuid = create_environment_with_tx(&mut tx, &selected_kernel, env_request, None, false)
            .await
            .map_err(|e| format!("创建环境 '{}' 失败: {}", env_request.name, e))?;

        created_uuids.push(env_uuid);
    }

    tx.commit().await.map_err(|e| e.to_string())?;

    Ok(created_uuids)
}

#[cfg(test)]
mod full_version_tests {
    use super::*;
    use crate::services::chrome_releases::{FULL_VERSION_KEY, is_full_release_of};
    use crate::{database, utils::DatabaseConfig};

    async fn test_ctx() -> SvcCtx {
        let mut config = DatabaseConfig::embedded("sqlite::memory:");
        config.max_connections = 1;
        config.min_connections = 1;
        let db = database::connect(&config).await.unwrap();
        database::migrate(&db).await.unwrap();
        crate::services::browser_kernels::import_default_catalog(&db).await.unwrap();
        SvcCtx { db }
    }

    fn config(window_info: serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "window_info": window_info, "basic_settings": {}, "fingerprint_settings": {},
            "device_settings": {}, "preference_settings": {}
        })
    }

    async fn stored_version(ctx: &SvcCtx, uuid: Uuid) -> Option<String> {
        let config = models::fetch_environment_config(&ctx.db, uuid).await.unwrap().unwrap();
        config.window_info.get(FULL_VERSION_KEY).and_then(serde_json::Value::as_str).map(str::to_string)
    }

    #[tokio::test]
    async fn the_version_is_fixed_at_creation_and_kept_by_edits() {
        let ctx = test_ctx().await;
        let window_info = serde_json::json!({
            "name": "fv", "system": "Windows", "kernel": "Chrome 156",
            // copied from a template: must not be reused
            "uaFullVersion": "156.0.8078.12"
        });
        let request: CreateEnvironmentRequest = serde_json::from_value(serde_json::json!({
            "name": "fv", "config": config(window_info)
        }))
        .unwrap();
        let uuid = create_environment_service(&ctx, &request).await.unwrap();
        let created = stored_version(&ctx, uuid).await.expect("a version is chosen at creation");
        assert!(is_full_release_of(&created, 156), "{created}");

        // the edit form sends window_info without the field: the stored version stays
        for _ in 0..5 {
            let update: UpdateEnvironmentRequest = serde_json::from_value(serde_json::json!({
                "uuid": uuid,
                "config": config(serde_json::json!({ "name": "fv", "system": "Windows", "kernel": "Chrome 156" }))
            }))
            .unwrap();
            update_environment_service(&ctx, &update).await.unwrap();
            assert_eq!(stored_version(&ctx, uuid).await.as_deref(), Some(created.as_str()));
        }
    }

    #[tokio::test]
    async fn create_environment_rolls_back_when_cookie_is_invalid() {
        let ctx = test_ctx().await;
        let request: CreateEnvironmentRequest = serde_json::from_value(serde_json::json!({
            "name": "rollback-create",
            "config": config(serde_json::json!({ "name": "rollback-create", "system": "Windows", "kernel": "Chrome 156" })),
            "urls": [{ "url": "https://example.com" }],
            "cookies": [{ "site": "https://example.com", "cookie_text": "invalid_cookie_without_equals" }]
        }))
        .unwrap();

        let err = create_environment_service(&ctx, &request).await.unwrap_err();
        assert!(err.contains("无效的 Cookie 格式"), "{err}");

        let env_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM environments")
            .fetch_one(&ctx.db)
            .await
            .unwrap();
        let url_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM environment_urls")
            .fetch_one(&ctx.db)
            .await
            .unwrap();
        assert_eq!(env_count, 0, "事务回滚后不应残留环境记录");
        assert_eq!(url_count, 0, "事务回滚后不应残留 URL 记录");
    }

    #[tokio::test]
    async fn update_environment_rolls_back_when_cookie_is_invalid() {
        let ctx = test_ctx().await;
        let create_req: CreateEnvironmentRequest = serde_json::from_value(serde_json::json!({
            "name": "original-name",
            "config": config(serde_json::json!({ "name": "original-name", "system": "Windows", "kernel": "Chrome 156" })),
            "urls": [{ "url": "https://original.example.com" }]
        }))
        .unwrap();
        let uuid = create_environment_service(&ctx, &create_req).await.unwrap();

        let update_req: UpdateEnvironmentRequest = serde_json::from_value(serde_json::json!({
            "uuid": uuid,
            "name": "mutated-name",
            "urls": [{ "url": "https://mutated.example.com" }],
            "cookies": [{ "site": "https://example.com", "cookie_text": "broken_cookie" }]
        }))
        .unwrap();

        assert!(update_environment_service(&ctx, &update_req).await.is_err());

        let env = models::fetch_environment_by_uuid(&ctx.db, uuid)
            .await
            .unwrap()
            .unwrap();
        let urls = models::fetch_environment_urls(&ctx.db, uuid).await.unwrap();
        assert_eq!(env.name, "original-name", "事务回滚后原环境名不应被修改");
        assert_eq!(urls.len(), 1);
        assert_eq!(urls[0].url, "https://original.example.com");
    }
}
