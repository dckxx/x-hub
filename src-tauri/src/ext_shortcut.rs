//! 扩展快捷键（方案与决策：`docs/extension-shortcut-plan.md`）。
//!
//! 链路：manifest `actions[].shortcut` 声明槽位 → [`plan`] 纯函数裁定四态
//! （active / unbound / conflict / invalid / disabled）→ [`sync`] 把 active 的键注册到 OS
//! 并登记到注册表 → `shortcut.rs` 的 with_handler 命中后 [`emit_fired`] → 主窗前端打开
//! surface 并经 `sendEventToExtension` 投递 `shortcut` 事件给扩展页面。
//!
//! 两条红线：
//! ① **注册/反注册只能在 async runtime 里做**（`recorder.rs:351` 同款）：global_shortcut 的
//!    register/unregister 要等热键事件循环线程回话，而 with_handler → emit → listen 是同步链，
//!    在那条链上再等它 = 互相等死。本文件的 [`sync`] / [`set_key`] 全是 async，`remove_extension`
//!    只从同步 Tauri 命令（卸载 / 关权限）进来，不在 emit 链上。
//! ② **宿主键 > 扩展键，双向都不让保存**：扩展键撞宿主键 → [`plan`] 标 conflict 不注册、
//!    [`set_key`] 返回 CONFLICT 不写；用户改宿主键撞扩展 active 键 → `commands.rs` 的
//!    `conflicts_with_other` 经 [`active_keys`] 拦下。
//!
//! 键值两个来源：manifest 默认键 < `.permissions.json` 的 `shortcut:<actionId>` →
//! `{ "key": "Alt+Y", "enabled": false }`（用户在设置页改 / 扩展经桥 API 改都写这里，
//! 扩展升级不冲掉）。每扩展最多 [`MAX_PER_EXT`] 个带 `shortcut` 字段的 action（含空槽位）。

use std::collections::HashMap;
use std::str::FromStr;
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_global_shortcut::Shortcut;

use crate::config::AppConfig;
use crate::extension::{ExtensionEntry, ExtensionShortcutInfo};

/// manifest 权限名
pub const PERMISSION: &str = "shortcut";
/// 每扩展可绑键的 action 上限（含 `shortcut: ""` 空槽位）
pub const MAX_PER_EXT: usize = 6;
/// 热键命中后广播给前端的事件名（payload [`FiredPayload`]，camelCase）
pub const EVT_FIRED: &str = "ext-shortcut";
/// 注册表变动后广播（设置页 / 扩展中心刷新）
pub const EVT_CHANGED: &str = "extension-shortcuts-changed";

/// 注册表项：一个已注册到 OS 的扩展热键
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub ext_id: String,
    pub ext_name: String,
    pub action_id: String,
    pub title: String,
    pub surface: String,
    /// 已注册的键串（= 生效键）
    pub key: String,
}

/// `plan()` 的一行：某扩展某 action 的裁定结果
#[derive(Clone, Debug, PartialEq)]
pub struct Planned {
    pub ext_id: String,
    pub ext_name: String,
    pub info: ExtensionShortcutInfo,
}

/// 设置页按扩展分组
#[derive(Clone, Debug, Serialize)]
pub struct ShortcutGroup {
    pub ext_id: String,
    pub ext_name: String,
    pub shortcuts: Vec<ExtensionShortcutInfo>,
}

/// 热键命中事件 payload
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FiredPayload {
    #[serde(rename = "extId")]
    pub ext_id: String,
    #[serde(rename = "extName")]
    pub ext_name: String,
    #[serde(rename = "actionId")]
    pub action_id: String,
    pub surface: String,
    pub title: String,
    /// 该扩展的独立窗（window 形态）此刻是否存在。`background` 动作据此分工：
    /// 独立窗在就由独立窗投递、否则归主窗——一条后台事件只投一处，两边用同一条规则
    #[serde(rename = "windowOpen")]
    pub window_open: bool,
}

// ---------------------------------------------------------------------------
// 注册表
// ---------------------------------------------------------------------------

static REGISTRY: OnceLock<Mutex<HashMap<u32, Entry>>> = OnceLock::new();

/// 扩展快捷键的全局串行锁：sync / remove_extension / set_key / set_enabled 互斥，
/// 避免注册表与 OS 状态失配、卸载后 in-flight sync 重新注册已删扩展的键
static SYNC_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn registry() -> &'static Mutex<HashMap<u32, Entry>> {
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn lock_registry() -> Result<std::sync::MutexGuard<'static, HashMap<u32, Entry>>, String> {
    registry().lock().map_err(|_| "INTERNAL: 快捷键注册表锁中毒".to_string())
}

/// 物理键归一 id（`Ctrl` 与 `CommandOrControl` 在 Windows 上同键）；解析失败返回 None
pub fn hotkey_id(key: &str) -> Option<u32> {
    Shortcut::from_str(key.trim()).ok().map(|s| s.id())
}

/// with_handler 用：O(1) 查表
pub fn lookup(id: u32) -> Option<Entry> {
    lock_registry().ok()?.get(&id).cloned()
}

/// 配置层预检用：当前实际占着 OS 热键的全部扩展键
pub fn active_keys() -> Vec<Entry> {
    lock_registry().map(|r| r.values().cloned().collect()).unwrap_or_default()
}

/// 热键命中 → 广播给前端（主窗 index.vue / 扩展独立窗各自监听）
pub fn emit_fired(app: &AppHandle, entry: &Entry) {
    let window_open = app
        .get_webview_window(&crate::extension::ext_window_label(&entry.ext_id))
        .is_some();
    let _ = app.emit(
        EVT_FIRED,
        FiredPayload {
            ext_id: entry.ext_id.clone(),
            ext_name: entry.ext_name.clone(),
            action_id: entry.action_id.clone(),
            surface: entry.surface.clone(),
            title: entry.title.clone(),
            window_open,
        },
    );
}

/// window 形态首次触发时，新窗还没加载完、前端监听未注册：先暂存这次动作，
/// 扩展窗挂载后经 `take_pending_ext_shortcut` 取走补投（不依赖窗口加载时序）
static PENDING_FIRED: OnceLock<Mutex<HashMap<String, Vec<FiredPayload>>>> = OnceLock::new();

fn pending_fired() -> &'static Mutex<HashMap<String, Vec<FiredPayload>>> {
    PENDING_FIRED.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 暂存一次待投递的 window 动作（同一扩展最多保留最近 8 条，避免窗口打不开时无限堆积）
pub fn stash_fired(p: FiredPayload) {
    if let Ok(mut m) = pending_fired().lock() {
        let list = m.entry(p.ext_id.clone()).or_default();
        list.push(p);
        if list.len() > 8 {
            let drop_n = list.len() - 8;
            list.drain(0..drop_n);
        }
    }
}

/// 扩展窗挂载后取走待投递动作（只清空该扩展；返回按发生顺序）
pub fn take_pending_fired(ext_id: &str) -> Vec<FiredPayload> {
    pending_fired()
        .lock()
        .ok()
        .and_then(|mut m| m.remove(ext_id))
        .unwrap_or_default()
}

#[tauri::command]
pub fn take_pending_ext_shortcut(ext_id: String) -> Vec<FiredPayload> {
    take_pending_fired(&ext_id)
}

/// 同步摘除某扩展的全部热键（卸载 / 关权限用；调用方是同步 Tauri 命令，不在 emit 链上）。
/// 单个反注册失败只记日志——注册表条目照样移除，否则卸载后残留一条永远触发不了的幽灵项
pub async fn remove_extension(app: &AppHandle, ext_id: &str) {
    let _guard = SYNC_LOCK.lock().await;
    let removed: Vec<Entry> = {
        let mut r = match lock_registry() {
            Ok(r) => r,
            Err(_) => return,
        };
        let ids: Vec<u32> = r
            .iter()
            .filter(|(_, e)| e.ext_id == ext_id)
            .map(|(id, _)| *id)
            .collect();
        ids.into_iter().filter_map(|id| r.remove(&id)).collect()
    };
    for e in removed {
        if let Err(err) = crate::shortcut::unregister_toggle_shortcut(app, &e.key) {
            log::warn!("[快捷键] 摘除扩展 {ext_id} 的「{}」（{}）失败: {err}", e.title, e.key);
        }
    }
}

// ---------------------------------------------------------------------------
// overrides 读写
// ---------------------------------------------------------------------------

fn override_key(action_id: &str) -> String {
    format!("shortcut:{action_id}")
}

/// 读某 action 的用户覆盖：`(key?, enabled)`。兼容纯 bool 旧写法（= 开关）
fn read_action_override(ov: &Map<String, Value>, action_id: &str) -> (Option<String>, bool) {
    match ov.get(&override_key(action_id)) {
        Some(Value::Object(o)) => (
            o.get("key")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|k| !k.is_empty())
                .map(str::to_string),
            o.get("enabled").and_then(Value::as_bool).unwrap_or(true),
        ),
        Some(Value::Bool(b)) => (None, *b),
        _ => (None, true),
    }
}

/// 写某 action 的覆盖：`key` 为 `Some(None)` = 删 key（恢复默认）；`enabled` 同理。
/// 对象空了就把整个 key 删掉（文件里不留 `{}`）
fn write_action_override(
    ov: &mut Map<String, Value>,
    action_id: &str,
    key: Option<Option<String>>,
    enabled: Option<bool>,
) {
    let k = override_key(action_id);
    let mut obj = match ov.remove(&k) {
        Some(Value::Object(o)) => o,
        Some(Value::Bool(b)) => Map::from_iter([("enabled".to_string(), Value::Bool(b))]),
        _ => Map::new(),
    };
    match key {
        Some(Some(k)) => {
            obj.insert("key".into(), Value::String(k));
        }
        Some(None) => {
            obj.remove("key");
        }
        None => {}
    }
    // enabled = true 是默认态，不存（与权限覆盖「开启即删覆盖项」同口径），对象才可能清空
    if let Some(true) = enabled {
        obj.remove("enabled");
    } else if let Some(false) = enabled {
        obj.insert("enabled".into(), Value::Bool(false));
    }
    if obj.is_empty() {
        ov.remove(&k);
    } else {
        ov.insert(k, Value::Object(obj));
    }
}

fn load_overrides(
    app: &AppHandle,
    entries: &[ExtensionEntry],
) -> HashMap<String, Map<String, Value>> {
    entries
        .iter()
        .filter(|e| !e.invalid)
        .map(|e| (e.id.clone(), crate::extension::read_permission_overrides(app, &e.id)))
        .collect()
}

// ---------------------------------------------------------------------------
// plan：纯函数裁定
// ---------------------------------------------------------------------------

/// 宿主六个快捷键（配置值，**无论启用与否**——与 `commands.rs` 配置层预检同口径）
fn host_keys(cfg: &AppConfig) -> [(&'static str, String); 6] {
    [
        ("主窗口", cfg.global_shortcut.clone()),
        ("剪贴板", cfg.clipboard_shortcut.clone()),
        ("搜索", cfg.search_shortcut.clone()),
        ("AI 对话", cfg.chat_shortcut.clone()),
        ("速记", cfg.notes_shortcut.clone()),
        ("截图", cfg.shot_shortcut.clone()),
    ]
}

fn finish(info: &mut ExtensionShortcutInfo, state: &str, reason: Option<String>) {
    info.state = state.to_string();
    info.reason = reason;
}

/// 由扫描结果算出每个带 `shortcut` 槽位的 action 的生效状态。输入顺序即「先到先得」顺序
/// （`scan_extensions` 已按名称排序）。`unbound` / `disabled` / `invalid` / `conflict`
/// 都不占键、不阻塞别的扩展。
pub fn plan(
    entries: &[ExtensionEntry],
    cfg: &AppConfig,
    overrides: &HashMap<String, Map<String, Value>>,
) -> Vec<Planned> {
    let mut out = Vec::new();
    // 已被占的物理键 → (扩展名, 动作名)
    let mut seen: HashMap<u32, (String, String)> = HashMap::new();
    let hosts = host_keys(cfg);
    for e in entries {
        // 扩展级跳过：仍列出其带 shortcut 槽位的 action 及原因（设置页要能看到为什么没生效）
        let skip_reason: Option<(&str, String)> = if e.invalid {
            Some(("invalid", "扩展无效（清单或入口不可用）".to_string()))
        } else if e.disabled {
            Some(("disabled", "扩展已被禁用".to_string()))
        } else if !e.missing_dependencies.is_empty() {
            Some(("invalid", format!("缺少依赖：{}", e.missing_dependencies.join("、"))))
        } else {
            None
        };
        if let Some((state, reason)) = skip_reason {
            for s in &e.shortcuts {
                out.push(Planned {
                    ext_id: e.id.clone(),
                    ext_name: e.name.clone(),
                    info: ExtensionShortcutInfo {
                        action_id: s.action_id.clone(),
                        title: s.title.clone(),
                        surface: s.surface.clone(),
                        shortcut: s.shortcut.clone(),
                        effective_key: s.shortcut.clone(),
                        customized: false,
                        state: state.to_string(),
                        reason: Some(reason.clone()),
                    },
                });
            }
            continue;
        }
        let ov = overrides.get(&e.id);
        let declared = e.permissions.iter().any(|p| p == PERMISSION);
        let perm_on = ov
            .and_then(|m| m.get(PERMISSION))
            .and_then(Value::as_bool)
            != Some(false);
        for (idx, s) in e.shortcuts.iter().enumerate() {
            let mut info = ExtensionShortcutInfo {
                action_id: s.action_id.clone(),
                title: s.title.clone(),
                surface: s.surface.clone(),
                shortcut: s.shortcut.clone(),
                effective_key: String::new(),
                customized: false,
                state: String::new(),
                reason: None,
            };
            let (ov_key, enabled) = ov
                .map(|m| read_action_override(m, &s.action_id))
                .unwrap_or((None, true));
            info.customized = ov_key.is_some();
            info.effective_key = ov_key.unwrap_or_else(|| s.shortcut.clone());

            let (state, reason) = if !declared {
                ("invalid", Some("未声明 shortcut 权限".to_string()))
            } else if !perm_on {
                ("disabled", Some("扩展的快捷键权限已被关闭".to_string()))
            } else if idx >= MAX_PER_EXT {
                ("invalid", Some(format!("超过上限（每扩展最多 {MAX_PER_EXT} 个）")))
            } else if info.effective_key.is_empty() {
                ("unbound", None)
            } else if !enabled {
                ("disabled", None)
            } else if let Err(msg) = crate::shortcut::validate_custom_shortcut(&info.effective_key) {
                ("invalid", Some(msg))
            } else {
                match hotkey_id(&info.effective_key) {
                    None => ("invalid", Some("快捷键格式无法识别".to_string())),
                    Some(id) => {
                        if let Some((label, _)) =
                            hosts.iter().find(|(_, k)| hotkey_id(k) == Some(id))
                        {
                            ("conflict", Some(format!("与「{label}」快捷键冲突")))
                        } else if let Some((other_ext, other_action)) = seen.get(&id) {
                            let reason = if other_ext == &e.name {
                                format!("本扩展的「{other_action}」也已占用此键")
                            } else {
                                format!("与扩展「{other_ext}」的「{other_action}」快捷键冲突")
                            };
                            ("conflict", Some(reason))
                        } else {
                            seen.insert(id, (e.name.clone(), s.title.clone()));
                            ("active", None)
                        }
                    }
                }
            };
            finish(&mut info, state, reason);
            out.push(Planned {
                ext_id: e.id.clone(),
                ext_name: e.name.clone(),
                info,
            });
        }
    }
    out
}

// ---------------------------------------------------------------------------
// sync / list / set
// ---------------------------------------------------------------------------

fn entry_of(p: &Planned) -> Option<(u32, Entry)> {
    let id = hotkey_id(&p.info.effective_key)?;
    Some((
        id,
        Entry {
            ext_id: p.ext_id.clone(),
            ext_name: p.ext_name.clone(),
            action_id: p.info.action_id.clone(),
            title: p.info.title.clone(),
            surface: p.info.surface.clone(),
            key: p.info.effective_key.clone(),
        },
    ))
}

/// 计划 ↔ 注册表求差集并 apply 到 OS。幂等，所有「扩展集 / 权限 / 键值可能变了」的时机都调它。
/// 返回本次新注册的个数。**必须在 async 上下文调用**（红线 ①）
pub async fn sync(app: AppHandle) -> Result<usize, String> {
    let _guard = SYNC_LOCK.lock().await;
    sync_locked(&app).await
}

/// 已持有 `SYNC_LOCK` 时的同步实现（set_key / set_enabled 在锁内直接调用，避免重入死锁）
async fn sync_locked(app: &AppHandle) -> Result<usize, String> {
    let entries = crate::extension::scan_extensions(app)?;
    let cfg = crate::config::load();
    let overrides = load_overrides(app, &entries);
    let planned = plan(&entries, &cfg, &overrides);
    let desired: HashMap<u32, Entry> = planned
        .iter()
        .filter(|p| p.info.state == "active")
        .filter_map(entry_of)
        .collect();
    let current = lock_registry()?.clone();

    // 1. 不再 desired 的：先反注册 OS 热键，再摘注册表（不持锁等 OS）
    for (id, entry) in &current {
        if desired.contains_key(id) {
            continue;
        }
        if let Err(e) = crate::shortcut::unregister_toggle_shortcut(app, &entry.key) {
            log::warn!(
                "[快捷键] 反注册扩展 {} 的「{}」（{}）失败: {e}",
                entry.ext_id,
                entry.title,
                entry.key
            );
        }
        lock_registry()?.remove(id);
    }
    // 2. 新键注册；同物理键换了归属（两个 action 互换键）只换元数据、OS 热键不动
    let mut registered = 0usize;
    for (id, entry) in desired {
        match current.get(&id) {
            Some(old) if *old == entry => continue,
            Some(_) => {
                lock_registry()?.insert(id, entry);
                continue;
            }
            None => {}
        }
        match crate::shortcut::register_toggle_shortcut(app, &entry.key) {
            Ok(()) => {
                lock_registry()?.insert(id, entry);
                registered += 1;
            }
            Err(e) => log::warn!(
                "[快捷键] 扩展 {} 的「{}」（{}）注册失败，可能正被其它程序占用: {e}",
                entry.ext_id,
                entry.title,
                entry.key
            ),
        }
    }
    let total = lock_registry()?.len();
    log::info!("[快捷键] 扩展快捷键同步完成：新注册 {registered} 个，当前生效 {total} 个");
    let _ = app.emit(EVT_CHANGED, ());
    Ok(registered)
}

/// 全部扩展的快捷键状态（设置页）。`plan` 判 active 但注册表里没有 = 注册失败（多半被别的
/// 程序占用），改标 invalid 并给原因——设置页不能显示一个「生效」却按了没反应的键
pub fn list(app: &AppHandle) -> Result<Vec<ShortcutGroup>, String> {
    let entries = crate::extension::scan_extensions(app)?;
    let cfg = crate::config::load();
    let overrides = load_overrides(app, &entries);
    let planned = plan(&entries, &cfg, &overrides);
    let reg = lock_registry()?.clone();
    let mut groups: Vec<ShortcutGroup> = Vec::new();
    for p in planned {
        let mut info = p.info;
        if info.state == "active" {
            let live = hotkey_id(&info.effective_key)
                .and_then(|id| reg.get(&id))
                .map(|e| e.ext_id == p.ext_id && e.action_id == info.action_id)
                .unwrap_or(false);
            if !live {
                finish(
                    &mut info,
                    "invalid",
                    Some("注册失败，该组合可能正被其它程序占用".to_string()),
                );
            }
        }
        match groups.last_mut() {
            Some(g) if g.ext_id == p.ext_id => g.shortcuts.push(info),
            _ => groups.push(ShortcutGroup {
                ext_id: p.ext_id,
                ext_name: p.ext_name,
                shortcuts: vec![info],
            }),
        }
    }
    Ok(groups)
}

/// 桥 API `shortcut.list`：只看自己
pub fn list_for(app: &AppHandle, ext_id: &str) -> Vec<ExtensionShortcutInfo> {
    list(app)
        .ok()
        .and_then(|g| g.into_iter().find(|g| g.ext_id == ext_id))
        .map(|g| g.shortcuts)
        .unwrap_or_default()
}

fn find_info(app: &AppHandle, ext_id: &str, action_id: &str) -> Option<ExtensionShortcutInfo> {
    list_for(app, ext_id)
        .into_iter()
        .find(|i| i.action_id == action_id)
}

/// 校验 actionId 确实是 manifest 里带 `shortcut` 槽位的动作（扩展只能在已声明槽位内改键）
fn require_slot(app: &AppHandle, ext_id: &str, action_id: &str) -> Result<String, String> {
    let dir = crate::ext_protocol::resolve_ext_dir(app, ext_id)?;
    let manifest = crate::extension::read_manifest(&dir)?;
    let action = manifest
        .actions
        .iter()
        .find(|a| a.id == action_id)
        .ok_or_else(|| format!("INVALID_ARGUMENT: 动作「{action_id}」不存在"))?;
    match action.shortcut.as_deref() {
        Some(_) => Ok(action.shortcut.clone().unwrap_or_default()),
        None => Err(format!(
            "INVALID_ARGUMENT: 动作「{action_id}」未声明为快捷键槽位（manifest 缺 shortcut 字段）"
        )),
    }
}

/// 改键冲突预检（与 `commands.rs` 配置层预检同口径）：宿主六键 → 其它 active 键。
/// 命中返回 `CONFLICT: …`，调用方原样透出且**不落盘**
fn check_conflict(cfg: &AppConfig, ext_id: &str, action_id: &str, key: &str) -> Result<(), String> {
    let Some(id) = hotkey_id(key) else {
        return Err("INVALID_ARGUMENT: 快捷键格式无法识别".into());
    };
    if let Some((label, _)) = host_keys(cfg).into_iter().find(|(_, k)| hotkey_id(&k) == Some(id)) {
        return Err(format!("CONFLICT: 与「{label}」快捷键冲突，请换一个组合"));
    }
    for e in active_keys() {
        if hotkey_id(&e.key) == Some(id) && !(e.ext_id == ext_id && e.action_id == action_id) {
            return Err(format!(
                "CONFLICT: 与扩展「{}」的「{}」快捷键冲突，请换一个组合",
                e.ext_name, e.title
            ));
        }
    }
    Ok(())
}

/// 改键唯一入口（宿主设置页命令与桥 API 共用）：槽位校验 → 键值校验 → 冲突预检 → 写
/// overrides → sync。`key = None` 恢复默认（删 overrides 的 key）。与默认键相同的键视同恢复默认
pub async fn set_key(
    app: AppHandle,
    ext_id: String,
    action_id: String,
    key: Option<String>,
) -> Result<ExtensionShortcutInfo, String> {
    let _guard = SYNC_LOCK.lock().await;
    let default_key = require_slot(&app, &ext_id, &action_id)?;
    let key = key
        .map(|k| k.trim().to_string())
        .filter(|k| !k.is_empty())
        .filter(|k| *k != default_key);
    let cfg = crate::config::load();
    if let Some(k) = &key {
        crate::shortcut::validate_custom_shortcut(k).map_err(|m| format!("INVALID_ARGUMENT: {m}"))?;
        check_conflict(&cfg, &ext_id, &action_id, k)?;
        // 冲突预检不只查注册表：用「改后的候选 overrides」跑一遍 plan，看该动作是否仍能 active
        // （覆盖与同扩展其它动作 / 扫描顺序靠前扩展的冲突，未同步前也能拦住）
        let entries = crate::extension::scan_extensions(&app)?;
        let mut candidate = load_overrides(&app, &entries);
        write_action_override(
            candidate.entry(ext_id.clone()).or_default(),
            &action_id,
            Some(key.clone()),
            None,
        );
        let planned = plan(&entries, &cfg, &candidate);
        if let Some(p) = planned.iter().find(|p| p.ext_id == ext_id && p.info.action_id == action_id) {
            if p.info.state == "conflict" {
                return Err(format!(
                    "CONFLICT: {}",
                    p.info.reason.clone().unwrap_or_else(|| "快捷键冲突".into())
                ));
            }
        }
    }
    let old_ov = crate::extension::read_permission_overrides(&app, &ext_id);
    crate::extension::update_permission_overrides(&app, &ext_id, |ov| {
        write_action_override(ov, &action_id, Some(key.clone()), None);
        Ok(())
    })?;
    log::info!(
        "[快捷键] 扩展 {ext_id} 的「{action_id}」改键为 {}",
        key.clone().unwrap_or_else(|| "<默认>".into())
    );
    if let Err(e) = sync_locked(&app).await {
        // 落盘成功但同步失败：回滚 overrides，保持设置页与实际注册一致
        let _ = crate::extension::write_permission_overrides(&app, &ext_id, &old_ov);
        let _ = sync_locked(&app).await;
        return Err(e);
    }
    find_info(&app, &ext_id, &action_id)
        .ok_or_else(|| format!("NOT_FOUND: 动作「{action_id}」不存在"))
}

/// 单个 action 开关：关 = 不注册但保留键值；开 = 按当前键值重新裁定
pub async fn set_enabled(
    app: AppHandle,
    ext_id: String,
    action_id: String,
    enabled: bool,
) -> Result<ExtensionShortcutInfo, String> {
    let _guard = SYNC_LOCK.lock().await;
    require_slot(&app, &ext_id, &action_id)?;
    let old_ov = crate::extension::read_permission_overrides(&app, &ext_id);
    crate::extension::update_permission_overrides(&app, &ext_id, |ov| {
        write_action_override(ov, &action_id, None, Some(enabled));
        Ok(())
    })?;
    log::info!(
        "[快捷键] 扩展 {ext_id} 的「{action_id}」快捷键 {}",
        if enabled { "启用" } else { "禁用" }
    );
    if let Err(e) = sync_locked(&app).await {
        let _ = crate::extension::write_permission_overrides(&app, &ext_id, &old_ov);
        let _ = sync_locked(&app).await;
        return Err(e);
    }
    find_info(&app, &ext_id, &action_id)
        .ok_or_else(|| format!("NOT_FOUND: 动作「{action_id}」不存在"))
}

// ---------------------------------------------------------------------------
// Tauri 命令（宿主前端用；桥 API 的 shortcut.* 在 xhub_api.rs 经 set_key / list_for 转发）
// ---------------------------------------------------------------------------

#[tauri::command]
pub fn list_extension_shortcuts(app: AppHandle) -> Result<Vec<ShortcutGroup>, String> {
    list(&app)
}

#[tauri::command]
pub async fn set_extension_shortcut_key(
    app: AppHandle,
    id: String,
    action_id: String,
    key: Option<String>,
) -> Result<ExtensionShortcutInfo, String> {
    set_key(app, id, action_id, key).await
}

#[tauri::command]
pub async fn set_extension_shortcut_enabled(
    app: AppHandle,
    id: String,
    action_id: String,
    enabled: bool,
) -> Result<ExtensionShortcutInfo, String> {
    set_enabled(app, id, action_id, enabled).await
}

#[tauri::command]
pub async fn sync_extension_shortcuts(app: AppHandle) -> Result<usize, String> {
    sync(app).await
}

/// `background` 动作命中但扩展没有任何活着的页面：右下角自绘通知（主窗此刻多半隐藏着，
/// 主窗内 toast 看不见）。事件本身由前端直接丢弃——入队等下次打开再补投会变成「过期快捷键」
#[tauri::command]
pub fn extension_shortcut_not_running(app: AppHandle, ext_name: String, action_title: String) {
    crate::notify::show_notice(
        &app,
        "info",
        &format!("「{ext_name}」未在运行"),
        &format!("快捷键「{action_title}」未生效：该扩展没有打开着的页面，请先打开它"),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extension::{ExtensionAction, ExtensionEntry, ModuleOptions};

    fn action(id: &str, title: &str, shortcut: Option<&str>) -> ExtensionShortcutInfo {
        ExtensionShortcutInfo {
            action_id: id.into(),
            title: title.into(),
            surface: "view".into(),
            shortcut: shortcut.unwrap_or("").into(),
            effective_key: String::new(),
            customized: false,
            state: String::new(),
            reason: None,
        }
    }

    fn entry(id: &str, name: &str, perms: &[&str], shortcuts: Vec<ExtensionShortcutInfo>) -> ExtensionEntry {
        ExtensionEntry {
            id: id.into(),
            name: name.into(),
            version: "1.0.0".into(),
            runtime: "web".into(),
            kind: "view".into(),
            surfaces: vec![],
            open_in: vec![],
            permissions: perms.iter().map(|s| s.to_string()).collect(),
            description: String::new(),
            author: None,
            category: None,
            icon: None,
            dir: String::new(),
            source: "installed".into(),
            invalid: false,
            error: None,
            disabled: false,
            missing_capabilities: vec![],
            missing_dependencies: vec![],
            depends_on: vec![],
            expose: vec![],
            actions: shortcuts
                .iter()
                .map(|s| ExtensionAction {
                    id: s.action_id.clone(),
                    title: s.title.clone(),
                    surface: s.surface.clone(),
                    shortcut: Some(s.shortcut.clone()),
                })
                .collect(),
            module_variants: vec![],
            module_options: ModuleOptions::default(),
            titlebar_position: None,
            installed_at: None,
            agent_tools: vec![],
            shortcuts,
        }
    }

    fn state_of<'a>(plan: &'a [Planned], ext: &str, action: &str) -> (&'a str, Option<String>) {
        let p = plan
            .iter()
            .find(|p| p.ext_id == ext && p.info.action_id == action)
            .unwrap_or_else(|| panic!("plan 里没有 {ext}/{action}"));
        (p.info.state.as_str(), p.info.reason.clone())
    }

    // 宿主键永远优先，且**不看宿主键启用与否**（与 commands.rs 配置层预检同口径）
    #[test]
    fn host_key_always_wins_over_extension() {
        let mut cfg = AppConfig::default();
        cfg.shot_shortcut_enabled = false;
        let e = entry(
            "a.ext",
            "A",
            &["shortcut"],
            vec![action("shot", "截图", Some("Ctrl+Shift+A"))],
        );
        let p = plan(&[e], &cfg, &HashMap::new());
        let (st, reason) = state_of(&p, "a.ext", "shot");
        assert_eq!(st, "conflict");
        assert!(reason.unwrap().contains("截图"));
    }

    #[test]
    fn first_scanned_extension_wins_on_tie() {
        let cfg = AppConfig::default();
        let a = entry("a.ext", "A", &["shortcut"], vec![action("x", "X", Some("Alt+T"))]);
        let b = entry("b.ext", "B", &["shortcut"], vec![action("y", "Y", Some("Alt+T"))]);
        let p = plan(&[a, b], &cfg, &HashMap::new());
        assert_eq!(state_of(&p, "a.ext", "x").0, "active");
        let (st, reason) = state_of(&p, "b.ext", "y");
        assert_eq!(st, "conflict");
        assert!(reason.unwrap().contains("A"));
    }

    #[test]
    fn same_extension_duplicate_key_second_loses() {
        let cfg = AppConfig::default();
        let a = entry(
            "a.ext",
            "A",
            &["shortcut"],
            vec![action("x", "X", Some("Alt+T")), action("y", "Y", Some("Alt+T"))],
        );
        let p = plan(&[a], &cfg, &HashMap::new());
        assert_eq!(state_of(&p, "a.ext", "x").0, "active");
        let (st, reason) = state_of(&p, "a.ext", "y");
        assert_eq!(st, "conflict");
        assert!(reason.unwrap().contains("本扩展"));
    }

    #[test]
    fn bare_letter_and_space_rejected() {
        let cfg = AppConfig::default();
        let a = entry(
            "a.ext",
            "A",
            &["shortcut"],
            vec![action("k", "K", Some("K")), action("sp", "空格", Some("Space"))],
        );
        let p = plan(&[a], &cfg, &HashMap::new());
        assert_eq!(state_of(&p, "a.ext", "k").0, "invalid");
        assert_eq!(state_of(&p, "a.ext", "sp").0, "invalid");
    }

    #[test]
    fn function_key_alone_accepted() {
        let cfg = AppConfig::default();
        let a = entry("a.ext", "A", &["shortcut"], vec![action("f8", "F8", Some("F8"))]);
        let p = plan(&[a], &cfg, &HashMap::new());
        assert_eq!(state_of(&p, "a.ext", "f8").0, "active");
    }

    #[test]
    fn missing_permission_is_invalid() {
        let cfg = AppConfig::default();
        let a = entry("a.ext", "A", &[], vec![action("x", "X", Some("Alt+T"))]);
        let p = plan(&[a], &cfg, &HashMap::new());
        let (st, reason) = state_of(&p, "a.ext", "x");
        assert_eq!(st, "invalid");
        assert!(reason.unwrap().contains("权限"));
    }

    #[test]
    fn user_closed_permission_disables_all() {
        let cfg = AppConfig::default();
        let a = entry("a.ext", "A", &["shortcut"], vec![action("x", "X", Some("Alt+T"))]);
        let ov = HashMap::from([("a.ext".to_string(), Map::from_iter([("shortcut".to_string(), Value::Bool(false))]))]);
        let p = plan(&[a], &cfg, &ov);
        assert_eq!(state_of(&p, "a.ext", "x").0, "disabled");
    }

    #[test]
    fn max_per_ext_enforced() {
        let cfg = AppConfig::default();
        let keys = ["Alt+1", "Alt+2", "Alt+3", "Alt+4", "Alt+5", "Alt+6", "Alt+7"];
        let a = entry(
            "a.ext",
            "A",
            &["shortcut"],
            keys.iter().map(|k| action(k, k, Some(k))).collect(),
        );
        let p = plan(&[a], &cfg, &HashMap::new());
        for k in &keys[..6] {
            assert_eq!(state_of(&p, "a.ext", k).0, "active", "{k}");
        }
        let (st, reason) = state_of(&p, "a.ext", "Alt+7");
        assert_eq!(st, "invalid");
        assert!(reason.unwrap().contains("上限"));
    }

    #[test]
    fn empty_shortcut_is_unbound_slot() {
        let cfg = AppConfig::default();
        let a = entry("a.ext", "A", &["shortcut"], vec![action("x", "X", Some(""))]);
        let p = plan(&[a], &cfg, &HashMap::new());
        assert_eq!(state_of(&p, "a.ext", "x").0, "unbound");
        // 空槽位计入上限：6 个空槽位 + 1 个带键 → 带键的那个超限
        let mut slots: Vec<ExtensionShortcutInfo> = (1..=6).map(|i| action(&format!("s{i}"), "s", Some(""))).collect();
        slots.push(action("k", "K", Some("Alt+T")));
        let b = entry("b.ext", "B", &["shortcut"], slots);
        let p = plan(&[b], &cfg, &HashMap::new());
        assert_eq!(state_of(&p, "b.ext", "k").0, "invalid");
    }

    #[test]
    fn user_disabled_action_skipped_and_does_not_block_others() {
        let cfg = AppConfig::default();
        let a = entry("a.ext", "A", &["shortcut"], vec![action("x", "X", Some("Alt+T"))]);
        let b = entry("b.ext", "B", &["shortcut"], vec![action("y", "Y", Some("Alt+T"))]);
        let ov = HashMap::from([(
            "a.ext".to_string(),
            Map::from_iter([(
                "shortcut:x".to_string(),
                Value::Object(Map::from_iter([("enabled".to_string(), Value::Bool(false))])),
            )]),
        )]);
        let p = plan(&[a, b], &cfg, &ov);
        assert_eq!(state_of(&p, "a.ext", "x").0, "disabled");
        // A 关掉的键不占位，B 同键照常生效
        assert_eq!(state_of(&p, "b.ext", "y").0, "active");
    }

    #[test]
    fn override_key_replaces_manifest_key() {
        let cfg = AppConfig::default();
        let a = entry("a.ext", "A", &["shortcut"], vec![action("x", "X", Some("Ctrl+Shift+A"))]);
        let ov = HashMap::from([(
            "a.ext".to_string(),
            Map::from_iter([(
                "shortcut:x".to_string(),
                Value::Object(Map::from_iter([("key".to_string(), Value::String("Alt+Y".into()))])),
            )]),
        )]);
        let p = plan(&[a], &cfg, &ov);
        let x = p.iter().find(|p| p.info.action_id == "x").unwrap();
        assert_eq!(x.info.state, "active");
        assert_eq!(x.info.effective_key, "Alt+Y");
        assert!(x.info.customized);
        assert_eq!(x.info.shortcut, "Ctrl+Shift+A", "原文保留");
    }

    #[test]
    fn disabled_extension_listed_as_disabled_without_taking_key() {
        let cfg = AppConfig::default();
        let mut a = entry("a.ext", "A", &["shortcut"], vec![action("x", "X", Some("Alt+T"))]);
        a.disabled = true;
        // 设置页要能看到「为什么没生效」：扩展级跳过仍列出条目，但状态 disabled、不占键
        let p = plan(&[a], &cfg, &HashMap::new());
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].info.state, "disabled");
        assert!(p[0].info.reason.is_some());
        let mut b = entry("b.ext", "B", &["shortcut"], vec![action("y", "Y", Some("Alt+T"))]);
        b.missing_dependencies = vec!["nope".into()];
        let p2 = plan(&[b], &cfg, &HashMap::new());
        assert_eq!(p2.len(), 1);
        assert_eq!(p2[0].info.state, "invalid");
        assert!(p2[0].info.reason.as_deref().unwrap_or("").contains("缺少依赖"));
        // 被禁用的扩展不占用键：同键的另一个扩展仍可 active
        let mut d = entry("d.ext", "D", &["shortcut"], vec![action("z", "Z", Some("Alt+T"))]);
        d.disabled = true;
        let e = entry("e.ext", "E", &["shortcut"], vec![action("w", "W", Some("Alt+T"))]);
        let p3 = plan(&[d, e], &cfg, &HashMap::new());
        assert!(p3.iter().any(|p| p.ext_id == "e.ext" && p.info.state == "active"));
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn command_or_control_normalizes_to_ctrl_on_windows() {
        let cfg = AppConfig::default();
        let a = entry(
            "a.ext",
            "A",
            &["shortcut"],
            // 故意用 Y：K 是搜索默认键，会先被宿主键优先规则截胡、测不到「两者同键」
            vec![action("x", "X", Some("CommandOrControl+Y")), action("y", "Y", Some("Ctrl+Y"))],
        );
        let p = plan(&[a], &cfg, &HashMap::new());
        assert_eq!(state_of(&p, "a.ext", "x").0, "active");
        assert_eq!(state_of(&p, "a.ext", "y").0, "conflict", "Windows 上两者是同一个物理键");
    }

    #[test]
    fn override_write_and_read_roundtrip() {
        let mut ov = Map::new();
        write_action_override(&mut ov, "x", Some(Some("Alt+Y".into())), None);
        assert_eq!(read_action_override(&ov, "x"), (Some("Alt+Y".into()), true));
        write_action_override(&mut ov, "x", Some(None), Some(false));
        assert_eq!(read_action_override(&ov, "x"), (None, false), "删 key 保留 enabled");
        write_action_override(&mut ov, "x", None, Some(true));
        assert!(ov.get("shortcut:x").is_none(), "对象空了整个 key 删掉");
        assert_eq!(read_action_override(&ov, "x"), (None, true));
        // 旧写法纯 bool 兼容
        let legacy = Map::from_iter([("shortcut:x".to_string(), Value::Bool(false))]);
        assert_eq!(read_action_override(&legacy, "x"), (None, false));
    }

    /// 验收用例 `examples/shortcut-demo`：真实 manifest 经「解析 → 声明层 → 裁定」必须得到
    /// README 表格里的六种状态。manifest 改坏、字段语义变化、裁定顺序回归都会在这里红
    #[test]
    fn demo_extension_plans_to_expected_states() {
        const DEMO: &str = include_str!("../../examples/shortcut-demo/manifest.json");
        let manifest: crate::extension::ExtensionManifest =
            serde_json::from_str(DEMO).expect("demo manifest 必须是合法 JSON");
        let declared = crate::extension::declared_shortcuts(&manifest);
        assert_eq!(declared.len(), MAX_PER_EXT, "六个带 shortcut 字段的 action，正好到上限");
        let e = entry("demo", "快捷键演示", &["shortcut"], declared);
        let p = plan(&[e], &AppConfig::default(), &HashMap::new());
        let expect = [
            ("open", "active"),
            ("toggle", "active"),
            ("tab2", "active"),
            ("conflict", "conflict"),
            ("bare", "invalid"),
            ("slot", "unbound"),
        ];
        for (id, st) in expect {
            assert_eq!(state_of(&p, "demo", id).0, st, "action {id}");
        }
        let (_, reason) = state_of(&p, "demo", "conflict");
        assert!(reason.unwrap().contains("截图"), "撞的是截图默认键，要点名");
        let (_, reason) = state_of(&p, "demo", "bare");
        assert!(reason.unwrap().contains("不能单独"), "裸字母要给可读原因");
    }

}
