use sqlx::Error;
use uuid::Uuid;

use crate::database::{Db, Pool, placeholders};

use crate::dto::PlatformAccountDto;

/// 创建平台账号
pub async fn insert_platform_account(
    pool: &Pool<Db>,
    platform_url: &str,
    platform_name: Option<&str>,
    account: &str,
    password: Option<&str>,
    remark: Option<&str>,
) -> Result<Uuid, Error> {
    let uuid: Uuid = sqlx::query_scalar(
        r#"
        INSERT INTO platform_accounts (platform_url, platform_name,
                                        account, password, remark)
        VALUES ($1, $2, $3, $4, $5)
        RETURNING uuid;
        "#,
    )
    .bind(platform_url)
    .bind(platform_name)
    .bind(account)
    .bind(password.map(crate::secret::protect))
    .bind(remark)
    .fetch_one(pool)
    .await?;

    Ok(uuid)
}

/// 查询平台账号列表
pub async fn fetch_platform_accounts(
    pool: &Pool<Db>,
    keyword: Option<&str>,
    platform_name: Option<&str>,
    status: Option<&str>,
    offset: i64,
    limit: i64,
) -> Result<Vec<PlatformAccountDto>, Error> {
    let keyword = keyword.map(|value| format!("%{}%", value.trim()));

    let recs = sqlx::query_as::<_, PlatformAccountDto>(
        r#"
        SELECT pa.id, pa.uuid, pa.platform_url, pa.platform_name,
               pa.account, pa.password, pa.status, pa.remark, pa.usage_count,
               (SELECT COUNT(*) FROM environment_accounts ea WHERE ea.account_uuid = pa.uuid) AS environments_count,
               pa.last_used_at, pa.created_at, pa.updated_at, pa.deleted_at
        FROM platform_accounts pa
        WHERE (
            $1 IS NULL
            OR pa.platform_url LIKE $1
            OR COALESCE(pa.platform_name, '') LIKE $1
            OR pa.account LIKE $1
            OR COALESCE(pa.remark, '') LIKE $1
          )
          AND ($2 IS NULL OR pa.platform_name = $2)
          AND ($3 IS NULL OR pa.status = $3)
          AND pa.deleted_at IS NULL
        ORDER BY pa.created_at DESC
        LIMIT $4 OFFSET $5
        "#,
    )
    .bind(keyword)
    .bind(platform_name)
    .bind(status)
    .bind(limit)
    .bind(offset)
    .fetch_all(pool)
    .await?;

    Ok(recs)
}

/// 查询平台账号总数
pub async fn fetch_platform_accounts_count(
    pool: &Pool<Db>,
    keyword: Option<&str>,
    platform_name: Option<&str>,
    status: Option<&str>,
) -> Result<i64, Error> {
    let keyword = keyword.map(|value| format!("%{}%", value.trim()));

    let count: i64 = sqlx::query_scalar(
        r#"
        SELECT COUNT(*) FROM platform_accounts
        WHERE (
            $1 IS NULL
            OR platform_url LIKE $1
            OR COALESCE(platform_name, '') LIKE $1
            OR account LIKE $1
            OR COALESCE(remark, '') LIKE $1
          )
          AND ($2 IS NULL OR platform_name = $2)
          AND ($3 IS NULL OR status = $3)
          AND deleted_at IS NULL
        "#,
    )
    .bind(keyword)
    .bind(platform_name)
    .bind(status)
    .fetch_one(pool)
    .await?;

    Ok(count)
}

/// 根据 UUID 查询平台账号
pub async fn fetch_platform_account_by_uuid(
    pool: &Pool<Db>,
    account_uuid: Uuid,
) -> Result<Option<PlatformAccountDto>, Error> {
    let rec = sqlx::query_as::<_, PlatformAccountDto>(
        r#"
        SELECT pa.id, pa.uuid, pa.platform_url, pa.platform_name,
               pa.account, pa.password, pa.status, pa.remark, pa.usage_count,
               (SELECT COUNT(*) FROM environment_accounts ea WHERE ea.account_uuid = pa.uuid) AS environments_count,
               pa.last_used_at, pa.created_at, pa.updated_at, pa.deleted_at
        FROM platform_accounts pa
        WHERE pa.uuid = $1 AND pa.deleted_at IS NULL
        "#,
    )
    .bind(account_uuid)
    .fetch_optional(pool)
    .await?;

    Ok(rec)
}

/// 更新平台账号
pub async fn update_platform_account(
    pool: &Pool<Db>,
    account_uuid: Uuid,
    platform_url: Option<&str>,
    platform_name: Option<&str>,
    account: Option<&str>,
    password: Option<&str>,
    remark: Option<&str>,
    status: Option<&str>,
) -> Result<(), Error> {
    sqlx::query(
        r#"
        UPDATE platform_accounts
        SET platform_url = COALESCE($1, platform_url),
            platform_name = COALESCE($2, platform_name),
            account = COALESCE($3, account),
            password = COALESCE($4, password),
            remark = COALESCE($5, remark),
            status = COALESCE($6, status)
        WHERE uuid = $7 AND deleted_at IS NULL
        "#,
    )
    .bind(platform_url)
    .bind(platform_name)
    .bind(account)
    .bind(password.map(crate::secret::protect))
    .bind(remark)
    .bind(status)
    .bind(account_uuid)
    .execute(pool)
    .await?;

    Ok(())
}

/// 增加账号使用次数
pub async fn increment_account_usage(pool: &Pool<Db>, account_uuid: Uuid) -> Result<(), Error> {
    sqlx::query(
        r#"
        UPDATE platform_accounts
        SET usage_count = usage_count + 1, last_used_at = CURRENT_TIMESTAMP
        WHERE uuid = $1 AND deleted_at IS NULL
        "#,
    )
    .bind(account_uuid)
    .execute(pool)
    .await?;

    Ok(())
}

/// 软删除平台账号
pub async fn delete_platform_account(pool: &Pool<Db>, account_uuid: Uuid) -> Result<(), Error> {
    sqlx::query(
        r#"
        UPDATE platform_accounts SET deleted_at = CURRENT_TIMESTAMP
        WHERE uuid = $1 AND deleted_at IS NULL
        "#,
    )
    .bind(account_uuid)
    .execute(pool)
    .await?;

    Ok(())
}

/// 批量软删除平台账号
pub async fn batch_delete_platform_accounts(
    pool: &Pool<Db>,
    account_uuids: &[Uuid],
) -> Result<u64, Error> {
    if account_uuids.is_empty() {
        return Ok(0);
    }

    let statement = format!(
        r#"
        UPDATE platform_accounts SET deleted_at = CURRENT_TIMESTAMP
        WHERE uuid IN ({}) AND deleted_at IS NULL
        "#,
        placeholders(1, account_uuids.len())
    );
    let mut query = sqlx::query(&statement);
    for uuid in account_uuids {
        query = query.bind(uuid);
    }
    let result = query.execute(pool).await?;

    Ok(result.rows_affected())
}

// ============ Environment Accounts ============

/// 关联环境和账号
pub async fn insert_environment_account(
    executor: impl sqlx::Executor<'_, Database = Db>,
    env_uuid: Uuid,
    account_uuid: Uuid,
    sort_order: i32,
) -> Result<(), Error> {
    sqlx::query(
        r#"
        INSERT INTO environment_accounts (environment_uuid, account_uuid, sort_order)
        VALUES ($1, $2, $3)
        ON CONFLICT (environment_uuid, account_uuid) DO UPDATE SET sort_order = $3;
        "#,
    )
    .bind(env_uuid)
    .bind(account_uuid)
    .bind(sort_order)
    .execute(executor)
    .await?;

    Ok(())
}

/// 移除环境和账号的关联
pub async fn remove_environment_account(
    pool: &Pool<Db>,
    env_uuid: Uuid,
    account_uuid: Uuid,
) -> Result<(), Error> {
    sqlx::query(
        r#"
        DELETE FROM environment_accounts
        WHERE environment_uuid = $1 AND account_uuid = $2;
        "#,
    )
    .bind(env_uuid)
    .bind(account_uuid)
    .execute(pool)
    .await?;

    Ok(())
}

/// 清空环境的所有账号关联
pub async fn clear_environment_accounts(pool: &Pool<Db>, env_uuid: Uuid) -> Result<(), Error> {
    sqlx::query(
        r#"
        DELETE FROM environment_accounts WHERE environment_uuid = $1;
        "#,
    )
    .bind(env_uuid)
    .execute(pool)
    .await?;

    Ok(())
}

/// 查询环境关联的所有账号
pub async fn fetch_environment_accounts(
    pool: &Pool<Db>,
    env_uuid: Uuid,
) -> Result<Vec<PlatformAccountDto>, Error> {
    let recs = sqlx::query_as::<_, PlatformAccountDto>(
        r#"
        SELECT pa.id, pa.uuid, pa.platform_url, pa.platform_name,
               pa.account, pa.password, pa.status, pa.remark, pa.usage_count,
               (SELECT COUNT(*) FROM environment_accounts ea2 WHERE ea2.account_uuid = pa.uuid) AS environments_count,
               pa.last_used_at, pa.created_at, pa.updated_at, pa.deleted_at
        FROM platform_accounts pa
        INNER JOIN environment_accounts ea ON pa.uuid = ea.account_uuid
        WHERE ea.environment_uuid = $1 AND pa.deleted_at IS NULL
        ORDER BY ea.sort_order
        "#,
    )
    .bind(env_uuid)
    .fetch_all(pool)
    .await?;

    Ok(recs)
}

/// 批量查询多个环境关联的账号
pub async fn fetch_environment_accounts_by_uuids(
    pool: &Pool<Db>,
    env_uuids: &[Uuid],
) -> Result<Vec<crate::dto::EnvironmentPlatformAccountRowDto>, Error> {
    if env_uuids.is_empty() {
        return Ok(vec![]);
    }

    let statement = format!(
        r#"
        SELECT ea.environment_uuid,
               pa.id, pa.uuid, pa.platform_url, pa.platform_name,
               pa.account, pa.password, pa.status, pa.remark, pa.usage_count,
               (SELECT COUNT(*) FROM environment_accounts ea2 WHERE ea2.account_uuid = pa.uuid) AS environments_count,
               pa.last_used_at, pa.created_at, pa.updated_at, pa.deleted_at
        FROM platform_accounts pa
        INNER JOIN environment_accounts ea ON pa.uuid = ea.account_uuid
        WHERE ea.environment_uuid IN ({}) AND pa.deleted_at IS NULL
        ORDER BY ea.environment_uuid, ea.sort_order
        "#,
        crate::database::placeholders(1, env_uuids.len())
    );
    let mut query = sqlx::query_as::<_, crate::dto::EnvironmentPlatformAccountRowDto>(&statement);
    for env_uuid in env_uuids {
        query = query.bind(env_uuid);
    }
    let recs = query.fetch_all(pool).await?;

    Ok(recs)
}
