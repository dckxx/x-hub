//! 云同步 Tauri 命令（前台触发口径，docs/plan.md「REST 增量 + 前台触发」）。
//!
//! 锁纪律：DbState 互斥锁**绝不跨 await**——每个锁段只做同步 DB 操作，
//! HTTP 调用在锁外；sync_now 的拉-合-推由多个锁段拼接完成。

use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, State};

use crate::commands::DbState;
use crate::sync::{api, assets, crypto, engine, pairing, repo};

fn lock<'a>(state: &'a State<'_, DbState>) -> Result<std::sync::MutexGuard<'a, rusqlite::Connection>, String> {
    state.0.lock().map_err(|e| format!("数据库锁不可用: {e}"))
}

/// 主人操作（账号 token）401：账号登录态失效，清设备绑定没用，提示重新登录
fn owner_auth_error(e: String) -> String {
    if e.starts_with("AUTH_REVOKED") {
        return "NOT_LOGGED_IN: 账号登录已失效，请先在「设置 → 账号」重新登录再开启云同步".to_string();
    }
    e
}

fn err_str(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// 自动同步节流的 meta 键 / 窗口：聚焦抖动、页面来回切都会触发，别每次都打服务端
const META_AUTO_SYNC_AT: &str = "auto_sync_at";
const AUTO_SYNC_MIN_INTERVAL_MS: i64 = 20_000;

/// 是否已开启云同步（有空间绑定 + 钥匙 + 设备 token）。自动路径的先决条件。
fn sync_ready(state: &State<'_, DbState>) -> bool {
    let Ok(conn) = lock(state) else { return false };
    let s = engine::status(&conn);
    s.space_id.is_some() && s.device_id.is_some() && s.key_ready
}

/// 设备/会话失效（api 层把 401/403 归一成 `AUTH_REVOKED:`）→ 清本地设备绑定并回到
/// 「未配对」，让同步面板重新出现「设置口令」入口（否则本机永远 401、界面还显示已开启）。
/// 只清 device 绑定，保留 space_id 与 record_key：重新开启走 rotate 路径即可，不必重建空间。
fn auth_error(state: &State<'_, DbState>, e: String) -> String {
    if !e.starts_with("AUTH_REVOKED") {
        return e;
    }
    crypto::clear_device_binding();
    if let Ok(conn) = lock(state) {
        let _ = repo::meta_del(&conn, engine::META_DEVICE);
    }
    "NOT_PAIRED: 设备授权已失效（可能在其它设备上被移除），请重新开启云同步".to_string()
}

/// 同步总状态（SyncPanel 首屏）
#[tauri::command]
pub fn sync_status(state: State<'_, DbState>) -> Result<Value, String> {
    let conn = lock(&state)?;
    let s = engine::status(&conn);
    Ok(json!({
        "paired": s.space_id.is_some() && s.device_id.is_some(),
        "keyReady": s.key_ready,
        "spaceId": s.space_id,
        "deviceId": s.device_id,
        "pullSeq": s.pull_seq,
        "pending": s.pending,
        "keyVersion": s.key_version,
    }))
}

/// 云端空间统计（`/sync/state` 的 record_count / bytes / entity_stats）。
///
/// 只给设置 → 云同步「同步空间」展示用：四类数量取 `entity_stats`（未删除记录；旧服务端
/// 没有这个键时前端回退本机计数），「总计」= 四类之和，「大小」= `bytes`（空间内密文载荷
/// 总字节，含墓碑、不含图片资产）。只读一次网络、不改本地数据；失败由前端显示占位。
#[tauri::command]
pub async fn sync_cloud_stats(state: State<'_, DbState>) -> Result<Value, String> {
    let (device_id, token) = device_creds()?;
    let resp = api::device_get("/sync/state", &token, &device_id)
        .await
        .map_err(|e| auth_error(&state, e))?;
    Ok(json!({
        "recordCount": resp["record_count"].as_u64().unwrap_or(0),
        "bytes": resp["bytes"].as_u64().unwrap_or(0),
        // 旧服务端没有 entity_stats：保留 null，让前端知道要回退本机统计
        "entityStats": resp.get("entity_stats").cloned().unwrap_or(Value::Null),
    }))
}

/// 开启云同步：设口令 → 派生 → 建空间 / 轮换桌面设备 → 绑定恢复校验值 → 落 meta 与钥匙串。
///
/// 两条硬约束：
/// 1. 派生必须用**服务端实际存储的 kdf_salt**：新建时即本端刚提交的盐，重装时是空间
///    创建时的旧盐（绝不能用新的随机盐，否则解不开既有密文）。
/// 2. `recovery_prf` 以 space_id 作 HKDF salt，而 space_id 建空间后才由服务端生成，
///    因此 recovery_hash 只能在建空间之后单独绑定（PUT /sync/spaces/:id/recovery-hash）。
#[tauri::command]
pub async fn sync_enable(state: State<'_, DbState>, passphrase: String) -> Result<Value, String> {
    if passphrase.trim().chars().count() < 8 {
        return Err("口令至少 8 位".into());
    }

    // 锁段 1：是否已有空间绑定（重装 = rotate，首开 = create）
    let (has_space, local_space_id) = {
        let conn = lock(&state)?;
        // 空串不算有空间（旧版 sync_disable 写过空串）
        let sid = repo::meta_get(&conn, engine::META_SPACE)
            .map_err(err_str)?
            .filter(|s| !s.trim().is_empty());
        (sid.is_some(), sid)
    };

    // 新建空间时盐由本端生成（服务端只存不复算）；此时还没拿到 space_id，
    // recovery_hash 先用随机占位值顶住（不参与任何派生），拿到 space_id 后立刻绑定真值。
    let local_salt: Option<[u8; 16]> = if has_space {
        None
    } else {
        Some(random_bytes(16)?.try_into().expect("16 字节盐"))
    };

    // HTTP（锁外）
    let resp = if let Some(salt) = &local_salt {
        api::owner_post("/sync/spaces", json!({
            "kdf_salt": crypto::hex_encode(salt),
            "kdf_params": kdf_params_json(),
            "recovery_hash": crypto::hex_encode(&random_bytes(32)?),
        })).await.map_err(owner_auth_error)?
    } else {
        api::owner_post("/sync/devices/rotate-desktop", json!({})).await.map_err(owner_auth_error)?
    };

    let space_id = resp["space_id"]
        .as_str()
        .map(str::to_string)
        .or(local_space_id)
        .ok_or("服务端缺 space_id")?;
    let device_token = resp["device_token"].as_str().ok_or("服务端缺 device_token")?.to_string();
    let device_id = resp["device_id"].as_str().ok_or("服务端缺 device_id")?.to_string();
    let key_version = resp["key_version"].as_i64().unwrap_or(1);

    // 派生口径 = 服务端存储的盐；新建时再校验它确实是我们提交的那个值。
    let server_salt = resp["kdf_salt"].as_str().unwrap_or_default().to_ascii_lowercase();
    let salt_bytes = match hex_to_bytes(&server_salt) {
        Ok(b) if b.len() == 16 => b,
        _ => {
            if local_salt.is_some() {
                let _ = api::owner_delete(&format!("/sync/spaces/{space_id}")).await;
            }
            return Err("服务端 kdf_salt 不合法（应为 32 位 hex）".into());
        }
    };
    if let Some(local) = &local_salt {
        if crypto::hex_encode(local) != server_salt {
            // 服务端没有按提交值存储：回滚刚建的空空间，避免留下无法恢复的空间
            let _ = api::owner_delete(&format!("/sync/spaces/{space_id}")).await;
            return Err("服务端返回的 kdf_salt 与提交值不一致，已回滚新建空间".into());
        }
    }

    let master = crypto::derive_master(&passphrase, &salt_bytes);
    let record_key = crypto::derive_record_key(&master, &space_id);
    let recovery_prf = crypto::derive_recovery_prf(&master, &space_id);

    // 绑定真实 recovery_hash：新建首绑；重装时顺带自愈旧版本写错的占位值。
    // 只改 hash 不动 salt / key_version，密文与 record_key 都不受影响。
    if let Err(e) = api::owner_put(
        &format!("/sync/spaces/{space_id}/recovery-hash"),
        json!({ "recovery_hash": sha256_hex(&recovery_prf) }),
    )
    .await
    {
        if local_salt.is_some() {
            let _ = api::owner_delete(&format!("/sync/spaces/{space_id}")).await;
            return Err(format!("初始化恢复凭据失败，已回滚新建空间: {e}"));
        }
        return Err(format!("更新恢复凭据失败: {e}"));
    }

    // 重装：先证明这枚口令能解开空间里已有的记录，再落钥匙（否则会静默用错口令同步出一堆 failed）。
    if local_salt.is_none() {
        verify_record_key(&device_token, &device_id, &record_key).await?;
    }

    if let Err(e) = crypto::store_keys(&record_key, &recovery_prf)
        .and_then(|_| crypto::store_device_token(&device_token))
        .and_then(|_| crypto::store_device_id(&device_id))
    {
        if local_salt.is_some() {
            let _ = api::owner_delete(&format!("/sync/spaces/{space_id}")).await;
        }
        return Err(format!("写入本机钥匙串失败{}{e}", if local_salt.is_some() { "，已回滚新建空间: " } else { ": " }));
    }

    // 锁段 2：落 meta；新空间标记初始全量推送
    {
        let conn = lock(&state)?;
        repo::meta_set(&conn, engine::META_SPACE, &space_id).map_err(err_str)?;
        repo::meta_set(&conn, engine::META_DEVICE, &device_id).map_err(err_str)?;
        repo::meta_set(&conn, engine::META_KEY_VERSION, &key_version.to_string()).map_err(err_str)?;
        engine::mark_all_dirty_if_first_push(&conn).map_err(err_str)?;
    }
    Ok(json!({ "spaceId": space_id, "deviceId": device_id }))
}

/// 出配对二维码（前置：已 enable）
#[tauri::command]
pub async fn sync_begin_pairing() -> Result<String, String> {
    pairing::begin().await
}

/// 轮询配对状态（配对弹窗打开期间 2s 一次）
///
/// completed 时顺手触发一轮同步：手机此刻已经能解密了，桌面必须先把数据推上去，
/// 否则用户在手机上点「立即同步」只会拉到空空间（本期实测的「同步不过来」）。
#[tauri::command]
pub async fn sync_poll_pairing(
    app: AppHandle,
    state: State<'_, DbState>,
    pairing_id: String,
) -> Result<Value, String> {
    let r = pairing::poll(&pairing_id).await?;
    if r.status == "completed" {
        // 绕过 20s 节流：这一轮是「手机刚加入」的关键动作，等不得
        let has_pending = {
            let conn = lock(&state)?;
            crate::sync::repo::outbox_list(&conn, 1)
                .map(|v| !v.is_empty())
                .unwrap_or(false)
        };
        if has_pending {
            match sync_now(app.clone(), state).await {
                Ok(v) => log::info!("[云同步] 配对完成，首轮同步: {v}"),
                Err(e) => log::warn!("[云同步] 配对完成后的首轮同步失败: {e}"),
            }
        }
    }
    Ok(json!({ "status": r.status, "deviceName": r.device_name }))
}

#[tauri::command]
pub async fn sync_pairing_cancel(pairing_id: String) -> Result<(), String> {
    pairing::cancel(&pairing_id).await
}

/// 一次完整同步轮：pull（分页解密合并）→ push（首批 outbox）→ stale 收敛再拉。
/// 应用过远端数据则发 `sync-applied` 事件让前端重载业务界面。
#[tauri::command]
pub async fn sync_now(app: AppHandle, state: State<'_, DbState>) -> Result<Value, String> {
    // 锁段 1：读绑定与钥匙
    let (_space_id, device_id) = {
        let conn = lock(&state)?;
        let s = engine::status(&conn);
        match (s.space_id, s.device_id) {
            (Some(s), Some(d)) => (s, d),
            _ => return Err("NOT_PAIRED: 尚未开启云同步".into()),
        }
    };
    let record_key = crypto::load_record_key().ok_or("NO_KEY: 请先设置同步口令")?;
    let device_token = crypto::load_device_token().ok_or("NOT_PAIRED: 请重新开启云同步")?;

    // ---- pull ----
    // 只读游标：别为了一个数字再调 engine::status（那里面会再读一次系统钥匙串）
    let mut pull_seq: i64 = {
        let conn = lock(&state)?;
        repo::meta_get(&conn, engine::META_PULL_SEQ)
            .map_err(err_str)?
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    };
    let mut applied_total = 0usize;
    let mut failed_total = 0usize;
    // 本地版本比远端新、已重新标脏等下轮推回云端的条数：界面要明确提示
    //（否则用户只会看到「同步完成」，不知道自己这边有改动没上去）
    let mut local_newer_total = 0usize;
    // 父行还没落库而暂时应用不了的记录：留在内存里，整轮拉完再补一次（不再多发一次 HTTP 猜窗口）
    let mut deferred_changes: Vec<serde_json::Value> = Vec::new();
    // 当前版本的行解不开 = 钥匙不对（口令错 / 被篡改）。此时游标必须停在这一页之前，
    // 否则这批行一批过去就再也不重试，界面上却只显示「已是最新」。
    // 当前钥匙版本：判断「解不开」是口令不对（要停下来重试）还是历史密文（跳过即可）
    let key_version = {
        let conn = lock(&state)?;
        engine::status(&conn).key_version
    };
    for _page in 0..50 {
        let path = format!("/sync/changes?since={pull_seq}&limit=200");
        let resp = api::device_get(&path, &device_token, &device_id)
            .await
            .map_err(|e| auth_error(&state, e))?;
        let changes = resp["changes"].as_array().cloned().unwrap_or_default();
        if changes.is_empty() {
            break;
        }
        let failed_current;
        {
            let conn = lock(&state)?;
            let (stats, def) = engine::apply_remote_changes(&conn, &record_key, &changes, key_version).map_err(err_str)?;
            applied_total += stats.applied + stats.tombstoned;
            failed_total += stats.failed;
            local_newer_total += stats.local_newer;
            failed_current = stats.failed_current;
            for uid in def {
                if let Some(c) = changes.iter().find(|c| c["uid"].as_str() == Some(uid.as_str())) {
                    deferred_changes.push(c.clone());
                }
            }
        }
        // 游标用**本页最后一条的 seq**：head 是查完本页之后取的，并发写入时可能更大，
        // 跳过去等于永久丢行；next_since 在 has_more=false 时回的是请求里的 since，游标不前进。
        let page_last = changes
            .iter()
            .filter_map(|c| c["seq"].as_i64())
            .max()
            .unwrap_or(pull_seq);
        if failed_current > 0 {
            // 有当前版本的行解不开：停在本页之前，下轮重试同一页
            log::warn!(
                "[云同步] 本页有 {failed_current} 条当前版本记录处理失败（解密或应用失败，详见 engine 的「远端记录」日志；since={pull_seq}），游标停在此页前重试"
            );
            break;
        }
        if page_last <= pull_seq {
            log::warn!("[云同步] 拉取游标未前进（since={pull_seq}, last={page_last}），本轮停止分页");
            break;
        }
        pull_seq = page_last;
        // 首次全量同步可能连续几十页，每页都是串行解密 + 落库并抢 DB 锁：
        // 主动让出一拍，别把界面（同样走 DbState 的命令）整段饿住
        tokio::task::yield_now().await;
        if resp["has_more"].as_bool() != Some(true) {
            break;
        }
    }
    // deferred 重试：父行已在前面的页里落库，用同一批记录补一次（不额外请求）
    if !deferred_changes.is_empty() {
        let conn = lock(&state)?;
        if let Ok((stats, _)) = engine::apply_remote_changes(&conn, &record_key, &deferred_changes, key_version) {
            applied_total += stats.applied + stats.tombstoned;
            failed_total += stats.failed;
            local_newer_total += stats.local_newer;
        }
    }
    { let conn = lock(&state)?; repo::meta_set(&conn, engine::META_PULL_SEQ, &pull_seq.to_string()).map_err(err_str)?; }

    // ---- 载荷 schema 落后 → 一次性全量重推（必须在 pull 之后，见 engine::repush_if_schema_stale）----
    // 标脏失败只记日志、不阻断本轮同步（下轮再试）；版本号在下方 push 全部成功后才写。
    let repush: Option<usize> = {
        let conn = lock(&state)?;
        engine::repush_if_schema_stale(&conn).unwrap_or_else(|e| {
            log::warn!("[云同步] 载荷 schema 重推检查失败: {e}");
            None
        })
    };
    if let Some(n) = repush {
        log::info!("[云同步] 载荷 schema 版本低于 v{}，本轮重推 {} 条", engine::SCHEMA_REV, n);
    }
    let repushed = repush.unwrap_or(0);

    // 行级 schema_rev 的回执：ok / equal 用服务端回的 rev；rejected / 本地预检超限的
    // 条目也写 SCHEMA_REV——它们已从 outbox 丢弃、不会重试，不记的话下一轮
    // repush_if_schema_stale 的 rev 兜底会把它们重新标脏，变成每轮都重推一次。
    // stale（本端旧了）不记：下轮 pull 吸收远端版本后自然收敛。
    let mut rev_acks: Vec<(String, Option<String>, i64)> = Vec::new();

    // ---- push ----
    // 分批：条数与字节双预算（见 engine::PUSH_BATCH_*）。批间必须留出服务端的
    // 每空间 2s 频率窗口，否则第二批立刻 429、整轮同步失败——首次全量推送
    // 必然 >100 条，这条路径天天走。
    let mut pushed = 0usize;
    let mut push_failed = 0usize;
    let mut rejected_total = 0usize;
    // 被丢弃条目的可读标识（entity uid 标题），用于本轮末尾汇总一条日志。
    // 单条丢弃的明细日志在循环里已打，但一轮可能有几十条——汇总一行才好排查
    // 「到底哪几篇没上去」。
    let mut rejected_list: Vec<String> = Vec::new();
    for _batch_round in 0..50 {
        let batch = {
            let conn = lock(&state)?;
            engine::build_push_items(&conn, &record_key, engine::PUSH_BATCH_ITEMS, engine::PUSH_BATCH_BYTES)?
        };
        // 无需上云的条目（从未拿到 uid 就删掉的行）直接清，别占着 outbox 让 pending 常亮
        if !batch.skipped.is_empty() {
            let conn = lock(&state)?;
            engine::clear_consumed(&conn, &batch.skipped).map_err(err_str)?;
        }
        // 本地预检出的超限条目：清 outbox + 计入 rejected（SyncPanel 的
        // 「N 条被服务端拒收」提示随之带到界面），明细日志在 engine 里已打
        if !batch.oversize.is_empty() {
            rejected_total += batch.oversize.len();
            for e in &batch.oversize {
                rejected_list.push(format!("{}:{}", e.entity, e.uid.as_deref().unwrap_or("?")));
                // 记「已按当前 schema 尝试过」：超限行已被丢弃、不会重试，
                // 否则 rev 兜底会在下一轮把这条重新标脏、再加密一遍
                rev_acks.push((e.entity.clone(), e.uid.clone(), engine::SCHEMA_REV));
            }
            let conn = lock(&state)?;
            engine::clear_consumed(&conn, &batch.oversize).map_err(err_str)?;
        }
        if batch.items.is_empty() {
            break;
        }
        // 429 是节奏问题不是数据问题：退避后重试同一批（不重建批次，避免重新加密）
        let mut resp = None;
        let mut too_large = false;
        for attempt in 0..3 {
            match api::device_post("/sync/push", &device_token, &device_id, json!({ "items": batch.items })).await {
                Ok(v) => {
                    resp = Some(v);
                    break;
                }
                Err(e) if e.contains("RATE_LIMITED") => {
                    tokio::time::sleep(std::time::Duration::from_millis(1_500 * (attempt + 1) as u64)).await;
                }
                Err(e) if e.contains("TOO_LARGE") => {
                    too_large = true;
                    break;
                }
                Err(e) => return Err(auth_error(&state, e)),
            }
        }
        if too_large {
            // 整批因「含超限条目」被服务端退回（部署的服务端可能比本地预检默认值旧/小）：
            // 把预检阈值收紧到「本批最大单条密文以下」——重建批次时超限条目直接走本地
            // 预检（清 outbox + 明细日志），其余条目照常成批推，不再反复撞 413。
            // 阈值是运行时自适应的：每轮 413 都会继续收紧，几轮内收敛。
            let max_ct = batch
                .items
                .iter()
                .map(|it| it["payload_ct"].as_str().map(|s| s.len() * 3 / 4).unwrap_or(0))
                .max()
                .unwrap_or(0);
            engine::shrink_record_limit(max_ct.saturating_sub(1));
            log::warn!(
                "[云同步] 批内含超限条目（批 {} 条），单条预检阈值收紧到 {} B",
                batch.consumed.len(),
                engine::record_limit()
            );
            continue;
        }
        let Some(resp) = resp else {
            // 一直是 429：本轮放弃（outbox 原样保留，下轮接着推）
            push_failed += batch.items.len();
            break;
        };
        let results = resp["results"].as_array().cloned().unwrap_or_default();
        let mut consumed = Vec::new();
        let mut retry_later = false;
        for (i, r) in results.iter().enumerate() {
            // items 与 consumed 逐条对齐（engine::build_push_items 保证），下标可直接回查
            let Some(entry) = batch.consumed.get(i) else { break };
            match r["status"].as_str() {
                Some("ok") => {
                    consumed.push(entry.clone());
                    pushed += 1;
                    rev_acks.push((entry.entity.clone(), entry.uid.clone(), r["schema_rev"].as_i64().unwrap_or(engine::SCHEMA_REV)));
                }
                // equal = 服务端已是同一版本，收敛完成；记服务端当前 rev（老服务端不带键 → 按当前）
                Some("equal") => {
                    consumed.push(entry.clone());
                    rev_acks.push((entry.entity.clone(), entry.uid.clone(), r["schema_rev"].as_i64().unwrap_or(engine::SCHEMA_REV)));
                }
                // rejected = 服务端判定这条数据本身不可接受（非法 uid / 单条超上限等）。
                // 重试永远不会成功，**必须丢弃**：留着它当队列头会让后面所有条目
                // 永久推不上去（2026-11 实测：一条 476KB 笔记堵死整台设备）。
                // 只有 stale 才值得重试——那是本端旧了，重拉后自然收敛。
                Some("rejected") => {
                    rejected_total += 1;
                    rejected_list.push(format!("{}:{}", entry.entity, entry.uid.as_deref().unwrap_or("?")));
                    consumed.push(entry.clone());
                    // 同上：拒收是永久失败，行级 rev 记成当前，别让 rev 兜底每轮重推
                    rev_acks.push((entry.entity.clone(), entry.uid.clone(), engine::SCHEMA_REV));
                    log::warn!(
                        "[云同步] 服务端拒收，已跳过: entity={} uid={} reason={}",
                        entry.entity,
                        entry.uid.as_deref().unwrap_or(""),
                        r["error"].as_str().unwrap_or("unknown")
                    );
                }
                _ => { retry_later = true; push_failed += 1; }
            }
        }
        {
            let conn = lock(&state)?;
            engine::clear_consumed(&conn, &consumed).map_err(err_str)?;
        }
        if retry_later || results.len() < batch.consumed.len() { break; }
        // 还有下一批：等过服务端 2s 的推送频率窗口（首次全量推送可能连续几十批）
        tokio::time::sleep(std::time::Duration::from_millis(engine::PUSH_MIN_INTERVAL_MS)).await;
    }
    // 推成功的行记下服务端确认的 schema_rev（uid 为空的条目——从没拿到 uid 就删掉的行——跳过）。
    // 写失败只记日志：rev 表只是加速收敛的缓存，漏记一行的代价是下轮多重推一次。
    if !rev_acks.is_empty() {
        let conn = lock(&state)?;
        for (entity, uid, rev) in &rev_acks {
            let Some(uid) = uid else { continue };
            if let Err(e) = engine::set_row_schema_rev(&conn, entity, uid, *rev) {
                log::warn!("[云同步] 写行级 schema_rev 失败: entity={entity} uid={uid} {e}");
            }
        }
    }
    // 重推的收尾：push 循环结束且没有失败、outbox 已清空 → 云端已是当前 schema，写版本号。
    // - rejected 不阻塞（已被 clear_consumed 清掉，outbox 为空即视为完成）；
    // - stale → push_failed > 0 → 不写，下轮 pull 吸收远端新版本后继续推；
    // - 轮数上限（50 轮 × 100 条）中断 → outbox 非空 → 不写，下轮 sync_now 续推
    //   （已推成功的行会被再推一次，内容相同、戳不变，服务端判 equal，无害）；
    // - 同步期间用户的本地编辑也会让 outbox 非空，同样留给下轮。
    if repush.is_some() {
        if push_failed == 0 {
            let conn = lock(&state)?;
            let pending: i64 = conn.query_row("SELECT COUNT(*) FROM sync_outbox", [], |r| r.get(0)).map_err(err_str)?;
            if pending == 0 {
                repo::meta_set(&conn, engine::META_PAYLOAD_SCHEMA_VERSION, &engine::SCHEMA_REV.to_string()).map_err(err_str)?;
            }
        }
    }

    // ---- 图片资产：先下载本地缺失的，再补传云端缺的 ----
    // 单独一段而不是塞进 push 批次：正文单条上限 2MB，截图动辄 1~2MB，
    // 两者混在一条 payload 里会把笔记本身推到超限。
    // 失败不阻断本轮同步（文字已经上去了），下轮再补——与 outbox 失败的语义一致。
    let mut assets_uploaded = 0usize;
    let mut assets_downloaded = 0usize;
    let (space_id, key_version) = {
        let conn = lock(&state)?;
        (
            repo::meta_get(&conn, engine::META_SPACE).map_err(err_str)?.unwrap_or_default(),
            engine::status(&conn).key_version,
        )
    };
    if !space_id.is_empty() {
        // asset_key 由 record_key 现推（见 crypto::derive_asset_key）：老安装不用重新输口令
        let asset_key = crypto::derive_asset_key(&record_key, &space_id);

        // 网络调用全在锁外：先拿云端清单（失败按空集处理，多传幂等）。
        // 下载与上传都依赖它：下载要知道「云端有没有这张」，上传要知道「传过没有」。
        let remote = super::assets::remote_asset_ids(&device_token, &device_id)
            .await
            .unwrap_or_default();

        // ---- 下载：把正文引用、本地却缺失的图取回来 ----
        // 换机 / 重装 / 手滑删了 images 目录之后，笔记里的图只存在于云端。
        // 早于本条修复的版本只有上传没有下载，用户看到的是「图片全部打不开」。
        // 放在上传之前做：先补齐本地缺失，再算上传清单，避免刚下回来的图又被当成
        // 「云端没有」重传一遍。
        let missing = {
            let conn = lock(&state)?;
            super::assets::collect_missing_assets(&conn, &remote)
        };
        match missing {
            Ok(ids) if !ids.is_empty() => {
                log::info!("[云同步] 图片同步：本地缺失 {} 张，开始下载", ids.len());
                for id in &ids {
                    match super::assets::download_asset(
                        &device_token,
                        &device_id,
                        &asset_key,
                        &space_id,
                        id,
                    )
                    .await
                    {
                        Ok(Some(_)) => assets_downloaded += 1,
                        // 清单说云端有、实际 404：并发回收导致，跳过即可
                        Ok(None) => {}
                        Err(e) => log::warn!("[云同步] 图片下载失败 {id}: {e}"),
                    }
                }
                if assets_downloaded > 0 {
                    log::info!("[云同步] 图片同步：下载 {assets_downloaded} 张");
                }
            }
            Ok(_) => {}
            Err(e) => log::warn!("[云同步] 收集缺失图片失败: {e}"),
        }

        // 锁内只读正文，算完立刻放锁
        let pending = {
            let conn = lock(&state)?;
            super::assets::collect_pending_assets(&conn, &remote, key_version)
        };
        match pending {
            Ok(items) => {
                for (id, bytes) in &items {
                    match super::assets::upload_asset(
                        &device_token,
                        &device_id,
                        &asset_key,
                        &space_id,
                        key_version,
                        id,
                        bytes,
                    )
                    .await
                    {
                        Ok(_) => assets_uploaded += 1,
                        Err(e) => log::warn!("[云同步] 图片上传失败 {id}: {e}"),
                    }
                }
                if assets_uploaded > 0 {
                    log::info!("[云同步] 图片同步：上传 {assets_uploaded} 张");
                }

                // ---- 孤儿回收：云端有、但本地已无任何引用的图片删掉 ----
                //
                // ⚠️ 前置条件（缺一不可，否则**跳过回收**）：
                // 本轮的拉取与推送必须全部干净。原因：保留清单是从本地库算出来的，
                // 而本地库的内容可能还没收敛——
                //   · pull 有 failed → 有的笔记没解密落库，它引用的图片在清单里缺席
                //   · push 有 failed / rejected → 本地记录没上云，云端视角与本地不一致
                // 这两种情况下算出来的清单是**残缺的**，据此回收会删掉仍被引用的图片。
                // 虽然现在桌面端也会下载缺失的图（本函数上方那段），但回收删掉的是
                // **云端**副本：若某台设备本地也没有这张图，删了就再也取不回来。
                // 所以宁可留下孤儿资产（下轮干净时再回收），也绝不在没对账平时动手。
                let sync_clean = failed_total == 0 && push_failed == 0 && rejected_total == 0;
                if !sync_clean {
                    log::warn!(
                        "[云同步] 本轮同步未收敛（拉取失败 {failed_total} / 推送失败 {push_failed} / 被拒 {rejected_total}），跳过图片回收"
                    );
                } else {
                    let keep = {
                        let conn = lock(&state)?;
                        super::assets::local_referenced_asset_ids(&conn)
                    };
                    match keep {
                        Ok(keep) => {
                            // 清单空 → reclaim_remote_assets 内部直接 Err，不会发请求
                            match super::assets::reclaim_remote_assets(&device_token, &device_id, &keep).await {
                                Ok(0) => {}
                                Ok(n) => log::info!(
                                    "[云同步] 图片回收：删除 {n} 张云端孤儿资产（保留 {} 张）",
                                    keep.len()
                                ),
                                Err(e) => log::warn!("[云同步] 图片回收失败（下轮重试）: {e}"),
                            }
                        }
                        // 失败即跳过：残缺清单不能拿去删东西
                        Err(e) => log::warn!("[云同步] 计算保留清单失败，跳过回收: {e}"),
                    }
                }
            }
            Err(e) => log::warn!("[云同步] 收集待传图片失败: {e}"),
        }
    }

    // ---- 收敛：push 中出现 stale/equal 后窄拉一轮 ----
    // （MVP：整页轻拉一次；出现高频冲突再升级为按 uid 过滤）

    // 被丢弃条目汇总：这些**不会自动重试**（已清出 outbox），对用户等于永久不上云。
    // 打一条 WARN 把清单列全，排查「某条数据为什么别的设备看不到」时不用翻几十行日志。
    if !rejected_list.is_empty() {
        log::warn!(
            "[云同步] 本轮共 {} 条因体积超限/服务端拒收被丢弃（不会重试，需用户拆分后重新保存）: {}",
            rejected_list.len(),
            rejected_list.join(", ")
        );
    }

    // 应用过远端记录、或下载过图片，都要让前端重载。
    // 图片下载不走任何 *-changed 通道（Rust 直接写盘），前端不知道本地文件已补齐；
    // 只发 sync-applied 给记录是够的——前端收到后会刷新 notes，编辑器据此重挂图片。
    if applied_total > 0 || assets_downloaded > 0 {
        let _ = app.emit(
            "sync-applied",
            json!({ "applied": applied_total, "assetsDownloaded": assets_downloaded }),
        );
    }
    Ok(json!({
        "applied": applied_total,
        "pushed": pushed,
        "failed": failed_total + push_failed,
        // 被服务端按条拒收（数据本身不可接受，已跳过）：界面要明确告知，
        // 否则用户只会看到「同步完成」而某些条目悄悄没上云
        "rejected": rejected_total,
        // 本轮补传的图片张数（SyncPanel 可据此展示「同步了 N 张图」）
        "assets": assets_uploaded,
        // 本轮下载回来的图片张数（换机/重装时补齐本地缺失的图）
        "assetsDownloaded": assets_downloaded,
        // 本地版本更新、已重新标脏并在本轮推回云端的条数（旧版 desktop 不返回此键，前端按 0 处理）
        "localNewer": local_newer_total,
        // 本轮因载荷 schema 升级而全量重推的条数（前端据此提示「含 N 条协议升级重推」，
        // 免得用户看到突然推了几百条以为是故障；旧版 desktop 不返回此键，前端按 0 处理）
        "repushed": repushed,
    }))
}

/// 设备列表（数据端点）
#[tauri::command]
pub async fn sync_device_list(state: State<'_, DbState>) -> Result<Value, String> {
    let (device_id, token) = device_creds()?;
    api::device_get("/sync/devices", &token, &device_id)
        .await
        .map_err(|e| auth_error(&state, e))
}

/// 撤销某台设备（主人操作）
#[tauri::command]
pub async fn sync_revoke_device(device_id: String) -> Result<Value, String> {
    api::owner_post(&format!("/sync/devices/{device_id}/revoke"), json!({}))
        .await
        .map_err(owner_auth_error)
}

/// 关闭本机同步：吊销自己的设备行 + 清本地钥匙（云端密文保留）
#[tauri::command]
pub async fn sync_disable(state: State<'_, DbState>) -> Result<Value, String> {
    if let Ok((device_id, token)) = device_creds() {
        let _ = api::device_delete("/sync/devices/self", &token, &device_id).await;
    }
    crypto::clear_local_keys();
    {
        let conn = lock(&state)?;
        // 删键而不是写空串：sync_status 用「是否存在 + 非空」判 paired，写空串会让
        // 关闭后仍显示已开启，且口令入口（只在 !paired 时渲染）再也出不来
        let _ = repo::meta_del(&conn, engine::META_SPACE);
        let _ = repo::meta_del(&conn, engine::META_DEVICE);
        let _ = repo::meta_del(&conn, engine::META_PULL_SEQ);
        // ⚠️ `initial_pushed` 必须一起清：它是「本机已做过一次全量推送」的标记，
        // 而 sync_enable 重新开启时会建/轮换到一个**新空间**——那个空间里什么都没有。
        // 不清标记的后果（2026-12-06 实测）：重新开启后 mark_all_dirty_if_first_push
        // 直接返回 0，本地存量一条都不会推上去，云端永远空着。
        let _ = repo::meta_del(&conn, engine::META_INITIAL_PUSHED);
        // outbox 也要一并清空：它承载的是「推给旧空间」的意图，而旧空间的 device
        // 已经吊销。留着只会在新空间里重放一批旧处理态（且可能含用户已删的行）。
        // 新空间的全量推送由 initial_pushed 重置后重新标脏覆盖。
        let _ = conn.execute("DELETE FROM sync_outbox", []);
    }
    Ok(json!({ "ok": true }))
}

/// 更换同步口令（全量重加密轮换）。
///
/// 顺序**不可调换**，每一步都是为了让「中途失败也不会锁死空间」：
///
///   ① 拉取云端全部密文（用**旧钥匙**解密成明文）
///   ② 本地派生新 master / record_key（新盐由本端生成）
///   ③ 用**新钥匙**重新加密 → `POST /sync/repush`（只接受更高 key_version）
///   ④ 全部成功后**才**调 `/sync/spaces/:id/passphrase` 换服务端的盐与 key_version
///
/// 为什么必须最后才换 salt：`/passphrase` 一执行，服务端就声明「本空间用新盐 + 新
/// key_version」。若此刻库里还有旧钥匙密文，新钥匙解不开（AAD 里 key_version 不符）、
/// 旧盐又已被覆盖导致旧钥匙再也算不出来 —— 空间数据永久锁死。
/// 服务端侧还有一道门控（旧密文没搬完就 409），这里是第二道。
///
/// 只需要一个口令参数（新口令）；旧钥匙从系统钥匙串取，不需要用户再输一次旧口令。
#[tauri::command]
pub async fn sync_change_passphrase(
    app: AppHandle,
    state: State<'_, DbState>,
    new_passphrase: String,
) -> Result<Value, String> {
    if new_passphrase.trim().chars().count() < 8 {
        return Err("新口令至少 8 位".into());
    }

    // ---- 锁段 1：读绑定、旧 key_version、生成新盐 ----
    let (space_id, device_id, old_key_version) = {
        let conn = lock(&state)?;
        let s = engine::status(&conn);
        match (s.space_id, s.device_id) {
            (Some(sp), Some(d)) => (sp, d, s.key_version),
            _ => return Err("NOT_PAIRED: 尚未开启云同步".into()),
        }
    };
    let old_key = crypto::load_record_key().ok_or("NO_KEY: 请先设置同步口令")?;
    let device_token = crypto::load_device_token().ok_or("NOT_PAIRED: 请重新开启云同步")?;
    let new_salt: [u8; 16] = random_bytes(16)?.try_into().expect("16 字节盐");

    // ---- 拉取云端全部记录（锁外 HTTP）----
    // 换口令必须覆盖**云端所有行**，不只是本地已有的那些（别的设备可能推过本地没有的数据）。
    // 分页上限 50 页 × 200 条 = 1 万条封顶；超过就明确报错，别做半套。
    let mut all: Vec<serde_json::Value> = Vec::new();
    let mut since: i64 = 0;
    for _ in 0..50 {
        let resp = api::device_get(
            &format!("/sync/changes?since={since}&limit=200"),
            &device_token,
            &device_id,
        )
        .await
        .map_err(|e| auth_error(&state, e))?;
        let changes = resp["changes"].as_array().cloned().unwrap_or_default();
        if changes.is_empty() {
            break;
        }
        let page_last = changes
            .iter()
            .filter_map(|c| c["seq"].as_i64())
            .max()
            .unwrap_or(since);
        all.extend(changes);
        if resp["has_more"].as_bool() != Some(true) || page_last <= since {
            break;
        }
        since = page_last;
        tokio::task::yield_now().await;
    }
    if all.len() >= 50 * 200 {
        return Err("云端记录超过 1 万条，暂不支持在线换口令；请联系支持".into());
    }

    // ---- 逐条解密（旧钥匙）→ 重加密（新钥匙）----
    let new_master = crypto::derive_master(&new_passphrase, &new_salt);
    let new_record_key = crypto::derive_record_key(&new_master, &space_id);
    let new_recovery_prf = crypto::derive_recovery_prf(&new_master, &space_id);
    let new_key_version = old_key_version + 1;

    let mut items: Vec<serde_json::Value> = Vec::new();
    let mut failed = 0usize;
    for ch in &all {
        let entity = ch["entity"].as_str().unwrap_or_default();
        let uid = ch["uid"].as_str().unwrap_or_default();
        let updated_at = ch["updated_at"].as_i64().unwrap_or(0);
        let nonce_b64 = ch["nonce"].as_str().unwrap_or_default();
        let ct_b64 = ch["payload_ct"].as_str().unwrap_or_default();

        // 已经是新版本的行（重复执行 / 上次中途成功过）：原样搬过去，不必再解密
        if ch["key_version"].as_i64().unwrap_or(1) >= new_key_version {
            items.push(json!({
                "entity": entity,
                "uid": uid,
                "updated_at": updated_at,
                "deleted_at": ch["deleted_at"].clone(),
                "key_version": new_key_version,
                "nonce": nonce_b64,
                "payload_ct": ct_b64,
            }));
            continue;
        }

        let nonce = match decode_b64(nonce_b64) {
            Ok(v) if v.len() == crypto::NONCE_LEN => v,
            _ => {
                failed += 1;
                continue;
            }
        };
        let ct = match decode_b64(ct_b64) {
            Ok(v) => v,
            Err(_) => {
                failed += 1;
                continue;
            }
        };
        let plain = match crypto::open_record(
            &old_key,
            entity,
            uid,
            updated_at,
            nonce.as_slice().try_into().unwrap(),
            &ct,
        ) {
            Ok(p) => p,
            Err(_) => {
                // 旧钥匙解不开：要么本机钥匙不对，要么这批里混着更早的 key_version。
                // 直接放弃整轮 —— 带着「解不开的行」去换 salt 就是锁死空间。
                failed += 1;
                continue;
            }
        };
        let mut new_nonce = [0u8; crypto::NONCE_LEN];
        getrandom::fill(&mut new_nonce).map_err(err_str)?;
        let new_ct = crypto::seal_record(
            &new_record_key,
            entity,
            uid,
            updated_at,
            &plain,
            &new_nonce,
        )?;
        items.push(json!({
            "entity": entity,
            "uid": uid,
            "updated_at": updated_at,
            "deleted_at": ch["deleted_at"].clone(),
            "key_version": new_key_version,
            "nonce": base64_encode(&new_nonce),
            "payload_ct": base64_encode(&new_ct),
        }));
    }

    if failed > 0 {
        return Err(format!(
            "有 {failed} 条记录无法用当前口令解密，换口令已中止（空间未被改动）。\
             请确认本机同步正常后再试，或联系支持"
        ));
    }

    // ---- 把「本地有、云端还没有」的行也一起搬过去 ----
    // 只搬云端现有行会漏掉：用户刚建/刚改、还没推上去的条目。它们此刻只存在于本地，
    // 而换完口令后 outbox 里的脏标记仍在 —— 下一轮 sync_now 会用新钥匙推上去，
    // 所以这里**不需要**额外处理（也就不会漏）。加这段注释是为了说明「为什么可以不搬」，
    // 避免以后有人误以为漏了又加一层重复推送。
    if items.is_empty() {
        log::info!("[云同步] 换口令：云端没有密文要搬（空空间），直接换 salt");
    }

    // ---- 分批 repush（锁外 HTTP；条数与字节双预算同 push）----
    let mut resent = 0usize;
    for chunk in items.chunks(engine::PUSH_BATCH_ITEMS) {
        let resp = api::device_post(
            "/sync/repush",
            &device_token,
            &device_id,
            json!({ "items": chunk }),
        )
        .await
        .map_err(|e| auth_error(&state, e))?;
        let results = resp["results"].as_array().cloned().unwrap_or_default();
        for r in &results {
            match r["status"].as_str() {
                Some("ok") => resent += 1,
                // equal = 这一条已经是新版本（幂等重放），算成功
                Some("equal") => {}
                Some("rejected") => {
                    return Err(format!(
                        "重加密提交被拒收（{}）：换口令已中止，空间未被改动",
                        r["error"].as_str().unwrap_or("unknown")
                    ));
                }
                _ => {
                    return Err("重加密提交未获确认：换口令已中止，空间未被改动".into());
                }
            }
        }
        tokio::task::yield_now().await;
    }

    // ---- 图片资产重加密（必须在换盐之前；服务端同一道门控也查 sync_assets）----
    //
    // 资产钥匙从 record_key 再派生一层（crypto::derive_asset_key），换盐后旧 record_key
    // 再也算不出来 → 旧密文永久解不开。桌面端是唯一同时握有新旧钥匙的一方，必须在这里
    // 用旧钥匙解开、新钥匙重封——与上面的记录 repush 完全对称。
    // 服务端门控（routes.ts /passphrase）：`sync_assets.key_version < 目标版本` 的行数必须为 0，
    // 此前端到端只 repush 记录、从不碰图片，空间里只要有一张图换口令就必然 409。
    //
    // 取原图：本地有就直接用；本地没有（其它设备推的图）从云端下载旧密文用旧钥匙解开。
    // 不依赖「本机有没有那张图」——换口令必须覆盖云端**全部**资产，理由同记录。
    let remote_assets = assets::remote_asset_ids(&device_token, &device_id)
        .await
        .map_err(|e| auth_error(&state, e))?;
    let stale_assets: Vec<(String, i64)> = remote_assets
        .iter()
        .filter(|(_, kv)| **kv < new_key_version)
        .map(|(id, kv)| (id.clone(), *kv))
        .collect();
    let mut assets_done = 0usize;
    let mut assets_undecryptable = 0usize;
    let mut assets_failed = 0usize;
    if !stale_assets.is_empty() {
        let old_asset_key = crypto::derive_asset_key(&old_key, &space_id);
        let new_asset_key = crypto::derive_asset_key(&new_record_key, &space_id);
        for (id, kv) in &stale_assets {
            let bytes = match assets::read_asset_bytes(id) {
                Some(b) => b,
                None => {
                    // 比当前钥匙更老的版本（历史遗留）：old_asset_key 解不开，更早的钥匙也没了。
                    // 这类密文在当前口令下本就是死数据，换口令处理不了——留给「重建云端」。
                    if *kv != old_key_version {
                        assets_undecryptable += 1;
                        log::warn!("[云同步] 换口令：图片 {id} 是 key_version {kv} 的历史密文，当前钥匙解不开");
                        continue;
                    }
                    // download_asset 会顺手把图落到本地 images 目录——期望的副作用，本机从此也有这张图
                    match assets::download_asset(&device_token, &device_id, &old_asset_key, &space_id, id).await {
                        Ok(Some(_)) => match assets::read_asset_bytes(id) {
                            Some(b) => b,
                            None => {
                                assets_failed += 1;
                                continue;
                            }
                        },
                        Ok(None) => {
                            assets_failed += 1;
                            log::warn!("[云同步] 换口令：图片 {id} 云端已不存在，无法重加密");
                            continue;
                        }
                        Err(e) => {
                            assets_failed += 1;
                            log::warn!("[云同步] 换口令：图片 {id} 下载/解密失败: {e}");
                            continue;
                        }
                    }
                }
            };
            match assets::upload_asset(&device_token, &device_id, &new_asset_key, &space_id, new_key_version, id, &bytes)
                .await
            {
                Ok(_) => assets_done += 1,
                Err(e) => {
                    assets_failed += 1;
                    log::warn!("[云同步] 换口令：图片 {id} 重加密上传失败: {e}");
                }
            }
            tokio::task::yield_now().await;
        }
    }
    if assets_undecryptable > 0 {
        return Err(format!(
            "有 {assets_undecryptable} 张图片是更早口令留下的、当前口令也解不开的密文，换口令无法处理（空间未被改动）。\
             请改用「用本机数据重建云端」"
        ));
    }
    if assets_failed > 0 {
        // ⚠️ 重试必须用**同一个**新口令：已搬完的图片是用「本次新口令派生的 asset_key」封的、
        // key_version 已是 new_key_version；重试时若换了口令，stale 过滤（kv < new_key_version）
        // 会跳过它们、不重封——换盐后那批钥匙再也算不出来，图片永久解不开。文案必须说清。
        return Err(format!(
            "有 {assets_failed} 张图片重加密失败（网络或服务端拒绝），换口令已中止（盐未更换）。\
             再点一次「确认更换」会跳过已完成的、只补剩余的，但必须输入与本次相同的新口令——\
             已完成的图片是用本次新口令封的，换个口令它们在换盐后会永远解不开"
        ));
    }

    // ---- 换服务端的盐与 key_version（这一步一旦成功就不可逆）----
    // 注意是 POST（服务端 `sync.post("/sync/spaces/:id/passphrase")`），不是 PUT。
    api::owner_post(
        &format!("/sync/spaces/{space_id}/passphrase"),
        json!({
            "kdf_salt": crypto::hex_encode(&new_salt),
            "kdf_params": kdf_params_json(),
            "recovery_hash": sha256_hex(&new_recovery_prf),
            "expect_key_version": new_key_version,
        }),
    )
    .await
    .map_err(owner_auth_error)?;

    // ---- 落本机新钥匙（最后一步；失败则提示重新开启同步）----
    crypto::store_keys(&new_record_key, &new_recovery_prf)
        .map_err(|e| format!("服务端已换口令，但写入本机钥匙串失败：{e}。请关掉再重新开启云同步并输入新口令"))?;
    {
        let conn = lock(&state)?;
        repo::meta_set(&conn, engine::META_KEY_VERSION, &new_key_version.to_string()).map_err(err_str)?;
        // 游标重置：repush 给每条都分配了新的 seq（更高），不重置的话本机拉不到这些新密文。
        // 从 0 重扫是安全的：本地已有的行 updated_at 与远端相同 → 判 equal 直接跳过
        // （本地存的是明文，不需要替换密文）；本地缺的行才会真正落库。
        repo::meta_set(&conn, engine::META_PULL_SEQ, "0").map_err(err_str)?;
        // ⚠️ **不能**清 outbox：里面是「已改但还没推上去」的本地编辑。
        // repush 搬的是云端现有内容，不包含这些待推改动；清掉等于让它们永久丢失。
        // 留着反而正好——下一轮 sync_now 会用新 record_key 重新加密后推上去
        //（build_push_items 每次都按当前钥匙现加密，不会带上旧版本密文）。
    }

    log::info!(
        "[云同步] 换口令完成: space={space_id} key_version {old_key_version} → {new_key_version}，重加密记录 {resent} 条、图片 {assets_done} 张"
    );
    let _ = app.emit("sync-passphrase-changed", json!({ "keyVersion": new_key_version }));
    Ok(json!({
        "keyVersion": new_key_version,
        "reencrypted": resent,
        "total": items.len(),
        "assetsReencrypted": assets_done,
    }))
}

/// 删旧空间**之后**的失败路径统一收口：此时本机 meta 还指着已不存在的旧空间、钥匙串里
/// 是旧钥匙，留着就是一个「界面显示已开启、一同步就 404」的坏状态。统一清掉本机绑定，
/// 让界面回到「未开启」，用户只需重新开启并输入口令（本地业务数据完全不受影响）。
fn rebuild_failed(state: &State<'_, DbState>, reason: String) -> String {
    crypto::clear_local_keys();
    match lock(state) {
        Ok(conn) => {
            // 清理集合与 sync_disable 对齐（那边每条的「为什么」在这里同样成立）：
            // 旧空间已删，用户随后 enable 的是**另一个**新空间——残留 pull_seq 会让新空间
            // 从旧游标开始拉、漏掉其它设备随后推上来的记录；残留 initial_pushed 会让
            // mark_all_dirty_if_first_push 直接返回 0；outbox 承载的是推给旧空间的意图。
            let _ = repo::meta_del(&conn, engine::META_SPACE);
            let _ = repo::meta_del(&conn, engine::META_DEVICE);
            let _ = repo::meta_del(&conn, engine::META_PULL_SEQ);
            let _ = repo::meta_del(&conn, engine::META_INITIAL_PUSHED);
            let _ = conn.execute("DELETE FROM sync_outbox", []);
        }
        Err(e) => log::warn!("[云同步] 重建失败后清理本机绑定也失败: {e}"),
    }
    format!("{reason}。本机同步已重置为未开启，请重新开启云同步并输入同一口令（本地数据不受影响）")
}

/// 用本机数据重建云端：删旧空间 → 建新空间（新盐）→ 本地重置 → 首推全量。
///
/// 适用场景：云端存在本机**解不开**的记录（更早的 key_version / 钥匙不一致过），拉取永远
/// failed，而这些行本机既没有 uid 也没有墓碑，**全量重推覆盖不掉**——只有清空云端才能消灭。
///
/// ⚠️ 不可逆，调用方必须让用户二次确认并说清三件事：
/// 1. 旧空间连同全部密文与图片被删除；
/// 2. 其它设备的绑定随之失效，手机需要重新扫码配对（并输入本次的口令）；
/// 3. 其它设备尚未同步到本机的改动会丢失（调用方应先跑一轮 sync 尽量拉全）。
///
/// 口令 = 重建后的同步口令。新空间用新盐，`record_key`/`recovery_prf` 以 space_id 作 HKDF salt，
/// 钥匙串里的旧钥匙不能复用，必须由口令重新派生——这也是本命令要口令的唯一原因，
/// 并刻意**不**校验它与旧口令一致：旧空间可能整份都是解不开的垃圾，无从校验；
/// 重建本身就是「重置口令 + 重传数据」的一体操作，两遍输入已足以防手误。
#[tauri::command]
pub async fn sync_rebuild_from_local(
    app: AppHandle,
    state: State<'_, DbState>,
    passphrase: String,
) -> Result<Value, String> {
    let pw = passphrase.trim().to_string();
    if pw.chars().count() < 8 {
        return Err("口令至少 8 位".into());
    }

    // 锁段 1：读旧空间（删除走 owner 权限，不需要设备凭据）
    let old_space_id = {
        let conn = lock(&state)?;
        repo::meta_get(&conn, engine::META_SPACE)
            .map_err(err_str)?
            .filter(|s| !s.trim().is_empty())
            .ok_or("NOT_PAIRED: 尚未开启云同步")?
    };

    // ---- 2. 建新空间：盐由本端生成，服务端只存不复算（与 sync_enable 首开同口径）----
    // 随机数在删旧空间**之前**备好：删空间之后任何 `?` 都会绕过 rebuild_failed 留下坏状态。
    let salt: [u8; 16] = random_bytes(16)?.try_into().expect("16 字节盐");
    let placeholder_hash = crypto::hex_encode(&random_bytes(32)?);

    // ---- 1. 删旧空间（锁外 HTTP；从这一步起不可逆，后续任何失败都走 rebuild_failed）----
    api::owner_delete(&format!("/sync/spaces/{old_space_id}"))
        .await
        .map_err(|e| format!("删除旧空间失败，云端未被改动：{}", owner_auth_error(e)))?;

    let resp = api::owner_post("/sync/spaces", json!({
        "kdf_salt": crypto::hex_encode(&salt),
        "kdf_params": kdf_params_json(),
        // 占位：space_id 还没拿到，recovery_hash 只能建空间之后再绑（见下）
        "recovery_hash": placeholder_hash,
    }))
    .await
    .map_err(|e| rebuild_failed(&state, format!("新建空间失败：{}", owner_auth_error(e))))?;
    let space_id = resp["space_id"]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| rebuild_failed(&state, "服务端缺 space_id".into()))?;
    let device_token = resp["device_token"]
        .as_str()
        .ok_or_else(|| rebuild_failed(&state, "服务端缺 device_token".into()))?
        .to_string();
    let device_id = resp["device_id"]
        .as_str()
        .ok_or_else(|| rebuild_failed(&state, "服务端缺 device_id".into()))?
        .to_string();
    let key_version = resp["key_version"].as_i64().unwrap_or(1);

    // 派生口径 = 服务端实际存储的盐；新建时校验它确实是我们提交的那个值，
    // 否则本机按 A 盐派生、其它设备按服务端的 B 盐派生，永远对不上。
    let server_salt = resp["kdf_salt"].as_str().unwrap_or_default().to_ascii_lowercase();
    if server_salt != crypto::hex_encode(&salt) {
        let _ = api::owner_delete(&format!("/sync/spaces/{space_id}")).await;
        return Err(rebuild_failed(
            &state,
            "服务端返回的 kdf_salt 与提交值不一致，已回滚新建空间".into(),
        ));
    }

    let master = crypto::derive_master(&pw, &salt);
    let record_key = crypto::derive_record_key(&master, &space_id);
    let recovery_prf = crypto::derive_recovery_prf(&master, &space_id);

    // ---- 3. 绑真实 recovery_hash（recovery_prf 以 space_id 作 salt，只能建空间后算）----
    if let Err(e) = api::owner_put(
        &format!("/sync/spaces/{space_id}/recovery-hash"),
        json!({ "recovery_hash": sha256_hex(&recovery_prf) }),
    )
    .await
    {
        // 与 sync_enable 同位置一致：本机钥匙串还没落、没有任何设备能再访问这个空间，
        // 不删就是一个永久孤儿；删除失败只记日志（rebuild_failed 的文案才是用户要看的）
        let _ = api::owner_delete(&format!("/sync/spaces/{space_id}")).await;
        return Err(rebuild_failed(&state, format!("初始化恢复凭据失败，已回滚新建空间：{e}")));
    }

    // ---- 4. 落本机钥匙串（与 sync_enable 同样按 record/recovery → token → device_id 顺序）----
    if let Err(e) = crypto::store_keys(&record_key, &recovery_prf)
        .and_then(|_| crypto::store_device_token(&device_token))
        .and_then(|_| crypto::store_device_id(&device_id))
    {
        let _ = api::owner_delete(&format!("/sync/spaces/{space_id}")).await;
        return Err(rebuild_failed(&state, format!("写入本机钥匙串失败，已回滚新建空间：{e}")));
    }

    // ---- 5. 落 meta + 本地重置（清 outbox / 墓碑 / 游标，重新全量标脏）----
    //
    // 这一步在「钥匙串已换成新钥匙」之后：任何一处失败都必须走 rebuild_failed 收口，否则
    // 界面显示已开启、钥匙是新钥匙，而 outbox/墓碑/标脏还是旧状态——initial_pushed 还是 1，
    // 首推不会全量补标脏，本机大部分数据根本没推上去，用户却以为同步正常。
    // 块内只收集错误、不 `?`：conn（MutexGuard）还活着时调 rebuild_failed，它内部会再次
    // lock 同一把锁——std Mutex 不可重入，直接死锁。出了块 guard 已释放，再收口。
    let marked = {
        let conn = lock(&state).map_err(|e| rebuild_failed(&state, format!("获取数据库锁失败：{e}")))?;
        (|| -> Result<usize, String> {
            repo::meta_set(&conn, engine::META_SPACE, &space_id).map_err(err_str)?;
            repo::meta_set(&conn, engine::META_DEVICE, &device_id).map_err(err_str)?;
            repo::meta_set(&conn, engine::META_KEY_VERSION, &key_version.to_string()).map_err(err_str)?;
            // 新空间的 seq 从 0 起，游标必须归零
            repo::meta_set(&conn, engine::META_PULL_SEQ, "0").map_err(err_str)?;
            engine::reset_for_full_repush(&conn).map_err(err_str)
        })()
    };
    let marked = marked.map_err(|e| rebuild_failed(&state, format!("重置本地同步状态失败：{e}")))?;

    log::info!(
        "[云同步] 重建云端：旧空间 {old_space_id} 已删除 → 新空间 {space_id}，首推标脏 {marked} 条"
    );

    // ---- 6. 首推全量（sync_now 内部按批循环直到 outbox 空；图片按 x.assets 清单随后补传）----
    //
    // 走到这里空间、钥匙、meta 都已就位：推送失败只是暂时的，outbox 原样保留，
    // 下一轮「立即同步」/ 自动同步会接着推——所以失败**不**再走 rebuild_failed。
    let sync = sync_now(app, state).await.map_err(|e| {
        format!("云端空间已重建，但首轮推送未完成：{e}。点「立即同步」会继续推送，不会丢数据")
    })?;

    Ok(json!({
        "spaceId": space_id,
        "marked": marked,
        "sync": sync,
    }))
}

/// 自动同步（窗口聚焦 / 定时器 / 配对完成 / 本地改动后调用）。
#[tauri::command]
pub async fn sync_auto(app: AppHandle, state: State<'_, DbState>) -> Result<Value, String> {
    if !sync_ready(&state) {
        return Ok(json!({ "skipped": true, "reason": "not_ready" }));
    }
    // 自动同步开关（设置 → 数据与关于 → 云同步）：关 = 所有触发点（outbox 轮询 /
    // 定时对账 / 聚焦返回）全部空转，只有用户点「立即同步」（sync_now）才同步。
    // 放在节流之前：开关关闭时不该消耗节流时间戳，开了开关能立刻跑第一轮。
    if !crate::config::load().sync_auto_enabled {
        return Ok(json!({ "skipped": true, "reason": "disabled" }));
    }
    // 节流：同机 20s 内只跑一轮（聚焦/切页可能连续触发好几次）
    {
        let conn = lock(&state)?;
        let last = repo::meta_get(&conn, META_AUTO_SYNC_AT)
            .map_err(err_str)?
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(0);
        if engine::now_ms() - last < AUTO_SYNC_MIN_INTERVAL_MS {
            return Ok(json!({ "skipped": true, "reason": "throttled" }));
        }
        repo::meta_set(&conn, META_AUTO_SYNC_AT, &engine::now_ms().to_string()).map_err(err_str)?;
    }
    match sync_now(app, state).await {
        Ok(v) => Ok(v),
        Err(e) => {
            log::warn!("[云同步] 自动同步失败: {e}");
            Err(e)
        }
    }
}

fn device_creds() -> Result<(String, String), String> {
    let token = crypto::load_device_token().ok_or("NOT_PAIRED: 请重新开启云同步")?;
    let id = crypto::load_device_id().ok_or("NOT_PAIRED: 请重新开启云同步")?;
    Ok((id, token))
}

fn sha256_hex(b: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(b);
    crypto::hex_encode(&h.finalize())
}

fn kdf_params_json() -> String {
    json!({ "N": 32768, "r": 8, "p": 1, "dkLen": 64 }).to_string()
}

/// 重装场景的端到端校验：拉空间里的记录逐条试解，**任意一条能解开**就说明
/// 「服务端盐 + 输入口令」确实对得上。空空间（没有任何记录）无从验证，直接放行。
///
/// ⚠️ 不能只看第一条：`since=0` 取到的是**最旧**的记录，密钥轮换/换口令之后旧密文
/// 本来就解不开，只试第一条会把正确口令误报成 PASSPHRASE_MISMATCH。
async fn verify_record_key(device_token: &str, device_id: &str, record_key: &[u8; 32]) -> Result<(), String> {
    let resp = api::device_get("/sync/changes?since=0&limit=20", device_token, device_id).await?;
    let Some(changes) = resp["changes"].as_array() else {
        return Ok(());
    };
    if changes.is_empty() {
        return Ok(());
    }
    for change in changes {
        let entity = change["entity"].as_str().unwrap_or_default();
        let uid = change["uid"].as_str().unwrap_or_default();
        let updated_at = change["updated_at"].as_i64().unwrap_or(0);
        let Ok(nonce) = decode_b64(change["nonce"].as_str().unwrap_or_default()) else { continue };
        let Ok(ct) = decode_b64(change["payload_ct"].as_str().unwrap_or_default()) else { continue };
        let Ok(nonce) = <[u8; crypto::NONCE_LEN]>::try_from(nonce.as_slice()) else { continue };
        if crypto::open_record(record_key, entity, uid, updated_at, &nonce, &ct).is_ok() {
            return Ok(());
        }
    }
    Err("PASSPHRASE_MISMATCH: 口令不正确，或该空间的密钥已轮换；请核对口令后重试".into())
}

fn decode_b64(s: &str) -> Result<Vec<u8>, String> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.decode(s).map_err(|_| "记录编码不合法".to_string())
}

fn base64_encode(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn hex_to_bytes(s: &str) -> Result<Vec<u8>, String> {
    if s.len() % 2 != 0 {
        return Err("salt hex 长度不是偶数".into());
    }
    (0..s.len() / 2)
        .map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).map_err(|_| "salt hex 非法".to_string()))
        .collect()
}

fn random_bytes(n: usize) -> Result<Vec<u8>, String> {
    let mut v = vec![0u8; n];
    getrandom::fill(&mut v).map_err(err_str)?;
    Ok(v)
}
