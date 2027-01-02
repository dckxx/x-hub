//! 启动密码 / 主窗锁屏（只锁主窗口）。
//!
//! - 密码与恢复码只保存 scrypt 派生哈希，不存明文；数据存 `数据根/app_lock.json`，
//!   由后端独占管理（不进 AppConfig，前端只拿状态、走命令，哈希不出 Rust）。
//! - 「启动时需要密码」「从托盘/最小化恢复时需要密码」两个开关独立，存在同一个文件里。
//! - 锁屏 UI 在主窗前端（AppLockScreen.vue）；恢复时的锁屏请求由
//!   `tray::show_window` / `tray::toggle_window` 与主窗「最小化 → 还原」窗口事件
//!   通过 `app-lock-requested` 事件发给主窗前端。
//! - 恢复码在设置/修改/重置密码时生成一次并返回给前端展示（后端只存哈希，之后拿不回来）。
//!
//! ⚠️ 这是「防误看」级别的本机锁屏，不是数据加密：数据本身仍是明文 DB / 文件，
//! 能直接翻数据目录的人绕得过去。忘记密码且有恢复码可重置；恢复码也丢了，只能删掉
//! `app_lock.json` 清空锁屏设置（数据不受影响）。

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use scrypt::{scrypt as scrypt_kdf, Params};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};

const LOCK_FILE: &str = "app_lock.json";
const HASH_LEN: usize = 32;
/// scrypt N=2^14（16MB 内存）：release 构建几十毫秒级；本地锁屏不是云端口令，
/// 不取同步加密的 2^15（debug 构建会慢到每次数秒）。
const SCRYPT_LOG_N: u8 = 14;
const SCRYPT_R: u32 = 8;
const SCRYPT_P: u32 = 1;
const MIN_PASSWORD_CHARS: usize = 4;
const MAX_PASSWORD_CHARS: usize = 64;
/// 恢复码字母表：去掉 0/O、1/I 等易混字符
const RECOVERY_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const RECOVERY_CHARS: usize = 16;
/// 校验失败后的固定延迟（配合 scrypt 本身的耗时，降低连试速度）
const FAIL_DELAY_MS: u64 = 250;

/// 串行化 app_lock.json 的读-改-写（异步命令可能并发）
static IO_LOCK: Mutex<()> = Mutex::new(());

/// 「从隐藏 / 最小化恢复时需要密码」的锁存位：窗口恢复时前端可能还没挂载监听（或事件
/// 与窗口显示竞态），一次性事件会丢。置位后由 app_lock_status 带出，前端初始化与监听
/// 注册完后各读一次兜底；验证通过 / 恢复码重置成功 / 关闭密码 / 关掉恢复锁时清除。
static RESTORE_LOCK_PENDING: AtomicBool = AtomicBool::new(false);

fn io_lock() -> std::sync::MutexGuard<'static, ()> {
    IO_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
struct LockFile {
    version: u32,
    salt: String,
    hash: String,
    recovery_salt: String,
    recovery_hash: String,
    on_startup: bool,
    on_restore: bool,
}

impl Default for LockFile {
    fn default() -> Self {
        Self {
            version: 1,
            salt: String::new(),
            hash: String::new(),
            recovery_salt: String::new(),
            recovery_hash: String::new(),
            on_startup: false,
            on_restore: false,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppLockStatus {
    pub has_password: bool,
    pub on_startup: bool,
    pub on_restore: bool,
    /// 是否有一个尚未被用户解锁的「恢复锁屏」请求：前端启动 / 监听挂载后据此补锁，
    /// 防止 show 先于事件到达时闪出未锁内容，或事件丢失后恢复锁被绕过。
    pub pending_restore_lock: bool,
}

impl AppLockStatus {
    fn none() -> Self {
        Self {
            has_password: false,
            on_startup: false,
            on_restore: false,
            pending_restore_lock: false,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppLockSetupResult {
    pub recovery_code: String,
}

fn lock_path() -> PathBuf {
    crate::paths::data_root().join(LOCK_FILE)
}

fn read_lock() -> Option<LockFile> {
    let text = fs::read_to_string(lock_path()).ok()?;
    match serde_json::from_str::<LockFile>(&text) {
        Ok(file) if !file.hash.is_empty() => Some(file),
        Ok(_) => None,
        Err(e) => {
            log::warn!("[启动密码] 读取 app_lock.json 失败（按未设置处理）: {e}");
            None
        }
    }
}

fn write_lock(file: &LockFile) -> Result<(), String> {
    let path = lock_path();
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("创建启动密码目录失败: {e}"))?;
    }
    let tmp = path.with_extension("json.tmp");
    let json = serde_json::to_string_pretty(file).map_err(|e| e.to_string())?;
    fs::write(&tmp, json).map_err(|e| format!("写入启动密码失败: {e}"))?;
    fs::rename(&tmp, &path).map_err(|e| format!("保存启动密码失败: {e}"))?;
    Ok(())
}

fn random_bytes(n: usize) -> Result<Vec<u8>, String> {
    let mut buf = vec![0u8; n];
    getrandom::fill(&mut buf).map_err(|e| format!("随机数生成失败: {e}"))?;
    Ok(buf)
}

fn scrypt_hash(secret: &str, salt: &[u8]) -> Result<[u8; HASH_LEN], String> {
    let params = Params::new(SCRYPT_LOG_N, SCRYPT_R, SCRYPT_P, HASH_LEN)
        .map_err(|e| format!("口令参数无效: {e}"))?;
    let mut out = [0u8; HASH_LEN];
    scrypt_kdf(secret.as_bytes(), salt, &params, &mut out)
        .map_err(|e| format!("口令哈希失败: {e}"))?;
    Ok(out)
}

/// 常数时间比较（不因为前缀相同提前返回）
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn validate_password(password: &str) -> Result<(), String> {
    let n = password.chars().count();
    if n < MIN_PASSWORD_CHARS {
        return Err(format!("密码至少 {MIN_PASSWORD_CHARS} 位"));
    }
    if n > MAX_PASSWORD_CHARS {
        return Err(format!("密码最多 {MAX_PASSWORD_CHARS} 位"));
    }
    Ok(())
}

fn generate_recovery_code() -> Result<String, String> {
    let bytes = random_bytes(RECOVERY_CHARS)?;
    Ok(bytes
        .iter()
        .map(|b| RECOVERY_ALPHABET[(*b as usize) % RECOVERY_ALPHABET.len()] as char)
        .collect())
}

/// 恢复码展示格式：每 4 位一组用短横线隔开（校验时归一化会去掉，带不带横杠都能用）
fn format_recovery(code: &str) -> String {
    code.as_bytes()
        .chunks(4)
        .map(|c| String::from_utf8_lossy(c).into_owned())
        .collect::<Vec<_>>()
        .join("-")
}

/// 手动设置的恢复码校验：只允许字母/数字/空格/短横线，归一后 8–32 位。
fn normalize_custom_recovery(input: &str) -> Result<String, String> {
    if !input
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c.is_whitespace())
    {
        return Err("恢复码只能包含字母、数字、空格和短横线".into());
    }
    let code = normalize_recovery(input);
    let n = code.len();
    if n < 8 {
        return Err("自定义恢复码至少 8 位（字母或数字）".into());
    }
    if n > 32 {
        return Err("自定义恢复码最多 32 位（字母或数字）".into());
    }
    Ok(code)
}

/// 恢复码归一：去掉分隔符/空白并转大写（输入大小写、带不带横杠都能用）
fn normalize_recovery(input: &str) -> String {
    input
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_uppercase()
}

fn hex(bytes: &[u8]) -> String {
    crate::sync::crypto::hex_encode(bytes)
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    crate::sync::crypto::hex_decode(text)
}

/// 用给定密码与两个开关新建一份锁文件，并返回只此一次的恢复码。
/// `custom_recovery` 为 `Some` 时用用户手动设置的恢复码（校验后归一），`None` 时随机生成。
fn make_lock(
    password: &str,
    on_startup: bool,
    on_restore: bool,
    custom_recovery: Option<&str>,
) -> Result<(LockFile, String), String> {
    validate_password(password)?;
    let salt = random_bytes(16)?;
    let hash = scrypt_hash(password, &salt)?;
    let recovery = match custom_recovery {
        Some(custom) => normalize_custom_recovery(custom)?,
        None => generate_recovery_code()?,
    };
    let recovery_salt = random_bytes(16)?;
    let recovery_hash = scrypt_hash(&recovery, &recovery_salt)?;
    let file = LockFile {
        version: 1,
        salt: hex(&salt),
        hash: hex(&hash),
        recovery_salt: hex(&recovery_salt),
        recovery_hash: hex(&recovery_hash),
        on_startup,
        on_restore,
    };
    Ok((file, format_recovery(&recovery)))
}

fn verify_password_locked(file: &LockFile, password: &str) -> Result<bool, String> {
    let salt = unhex(&file.salt).ok_or("启动密码数据损坏：salt 无效")?;
    let expected = unhex(&file.hash).ok_or("启动密码数据损坏：hash 无效")?;
    let got = scrypt_hash(password, &salt)?;
    Ok(constant_time_eq(&got, &expected))
}

fn verify_recovery_locked(file: &LockFile, recovery_code: &str) -> Result<bool, String> {
    let salt = unhex(&file.recovery_salt).ok_or("恢复码数据损坏：salt 无效")?;
    let expected = unhex(&file.recovery_hash).ok_or("恢复码数据损坏：hash 无效")?;
    let got = scrypt_hash(&normalize_recovery(recovery_code), &salt)?;
    Ok(constant_time_eq(&got, &expected))
}

// ---------------- Tauri 命令 ----------------

/// 当前锁屏状态（前端拿这个决定显示什么，不拿任何哈希）
#[tauri::command]
pub fn app_lock_status() -> AppLockStatus {
    match read_lock() {
        Some(file) => AppLockStatus {
            has_password: true,
            on_startup: file.on_startup,
            on_restore: file.on_restore,
            pending_restore_lock: file.on_restore && RESTORE_LOCK_PENDING.load(Ordering::SeqCst),
        },
        None => AppLockStatus::none(),
    }
}

/// 首次设置密码（已设置过会被拒，改密码走 app_lock_change_password）。
/// 返回的恢复码只出现这一次，后端只存哈希。
#[tauri::command]
pub async fn app_lock_set_password(
    new_password: String,
    on_startup: bool,
    on_restore: bool,
    recovery_code: Option<String>,
) -> Result<AppLockSetupResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = io_lock();
        if read_lock().is_some() {
            return Err("已经设置过启动密码，请使用「修改密码」".to_string());
        }
        let custom = recovery_code
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let (file, recovery_code) = make_lock(&new_password, on_startup, on_restore, custom)?;
        write_lock(&file)?;
        RESTORE_LOCK_PENDING.store(false, Ordering::SeqCst);
        log::info!("[启动密码] 已设置密码（启动时={on_startup}，恢复时={on_restore}）");
        Ok(AppLockSetupResult { recovery_code })
    })
    .await
    .map_err(|e| format!("设置启动密码任务异常: {e}"))?
}

/// 修改密码：先验证当前密码；成功后重新生成恢复码（旧恢复码作废）。
#[tauri::command]
pub async fn app_lock_change_password(
    current_password: String,
    new_password: String,
    recovery_code: Option<String>,
) -> Result<AppLockSetupResult, String> {
    let result = tauri::async_runtime::spawn_blocking(move || {
        let _guard = io_lock();
        let old = read_lock().ok_or("尚未设置启动密码")?;
        if !verify_password_locked(&old, &current_password)? {
            return Err("当前密码不正确".to_string());
        }
        let custom = recovery_code
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let (file, recovery_code) = make_lock(&new_password, old.on_startup, old.on_restore, custom)?;
        write_lock(&file)?;
        RESTORE_LOCK_PENDING.store(false, Ordering::SeqCst);
        log::info!("[启动密码] 已修改密码（恢复码已重新生成）");
        Ok(AppLockSetupResult { recovery_code })
    })
    .await
    .map_err(|e| format!("修改启动密码任务异常: {e}"))?;
    if result.is_err() {
        tokio::time::sleep(std::time::Duration::from_millis(FAIL_DELAY_MS)).await;
    }
    result
}

/// 校验解锁密码。`Ok(false)` = 密码不对；`Err` = 未设置/数据损坏等。
#[tauri::command]
pub async fn app_lock_verify(password: String) -> Result<bool, String> {
    let result = tauri::async_runtime::spawn_blocking(move || {
        let _guard = io_lock();
        let file = read_lock().ok_or("尚未设置启动密码")?;
        verify_password_locked(&file, &password)
    })
    .await
    .map_err(|e| format!("校验启动密码任务异常: {e}"))?;
    match result {
        Ok(true) => {
            // 解锁成功：清掉恢复锁屏锁存位（下次 initAppLock 不会再补锁）
            RESTORE_LOCK_PENDING.store(false, Ordering::SeqCst);
            Ok(true)
        }
        Ok(false) => {
            tokio::time::sleep(std::time::Duration::from_millis(FAIL_DELAY_MS)).await;
            Ok(false)
        }
        Err(e) => Err(e),
    }
}

/// 忘记密码：用恢复码重置密码。成功后生成新的恢复码（旧恢复码同时作废）。
#[tauri::command]
pub async fn app_lock_reset_with_recovery(
    recovery_code: String,
    new_password: String,
) -> Result<AppLockSetupResult, String> {
    let result = tauri::async_runtime::spawn_blocking(move || {
        let _guard = io_lock();
        let old = read_lock().ok_or("尚未设置启动密码")?;
        let code = normalize_recovery(&recovery_code);
        if code.is_empty() || !verify_recovery_locked(&old, &code)? {
            return Err("恢复码不正确".to_string());
        }
        let (file, next_code) = make_lock(&new_password, old.on_startup, old.on_restore, None)?;
        write_lock(&file)?;
        RESTORE_LOCK_PENDING.store(false, Ordering::SeqCst);
        log::info!("[启动密码] 已用恢复码重置密码（恢复码已重新生成）");
        Ok(AppLockSetupResult {
            recovery_code: next_code,
        })
    })
    .await
    .map_err(|e| format!("重置启动密码任务异常: {e}"))?;
    if result.is_err() {
        tokio::time::sleep(std::time::Duration::from_millis(FAIL_DELAY_MS)).await;
    }
    result
}

/// 重新生成恢复码（需要当前密码）。用于恢复码丢了但人还解锁着的情况。
/// `recovery_code` 有值时按用户手动设置的来（校验后归一），空/缺省则随机生成。
#[tauri::command]
pub async fn app_lock_new_recovery(
    current_password: String,
    recovery_code: Option<String>,
) -> Result<AppLockSetupResult, String> {
    let result = tauri::async_runtime::spawn_blocking(move || {
        let _guard = io_lock();
        let old = read_lock().ok_or("尚未设置启动密码")?;
        if !verify_password_locked(&old, &current_password)? {
            return Err("当前密码不正确".to_string());
        }
        let custom = recovery_code
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let (file, recovery_code) =
            make_lock(&current_password, old.on_startup, old.on_restore, custom)?;
        write_lock(&file)?;
        RESTORE_LOCK_PENDING.store(false, Ordering::SeqCst);
        log::info!("[启动密码] 已重新生成恢复码（旧恢复码作废）");
        Ok(AppLockSetupResult { recovery_code })
    })
    .await
    .map_err(|e| format!("生成恢复码任务异常: {e}"))?;
    if result.is_err() {
        tokio::time::sleep(std::time::Duration::from_millis(FAIL_DELAY_MS)).await;
    }
    result
}

/// 改「启动时 / 恢复时」两个独立开关（需要已设置密码；不校验密码——能进设置页说明已经解锁）。
#[tauri::command]
pub fn app_lock_set_options(on_startup: bool, on_restore: bool) -> Result<AppLockStatus, String> {
    let _guard = io_lock();
    let mut file = read_lock().ok_or("请先设置启动密码")?;
    file.on_startup = on_startup;
    file.on_restore = on_restore;
    write_lock(&file)?;
    if !on_restore {
        RESTORE_LOCK_PENDING.store(false, Ordering::SeqCst);
    }
    log::info!("[启动密码] 触发时机已更新: 启动时={on_startup}，恢复时={on_restore}");
    Ok(AppLockStatus {
        has_password: true,
        on_startup,
        on_restore,
        pending_restore_lock: on_restore && RESTORE_LOCK_PENDING.load(Ordering::SeqCst),
    })
}

/// 关闭启动密码（需要当前密码）：删掉 app_lock.json，两个开关一并失效。
#[tauri::command]
pub async fn app_lock_disable(current_password: String) -> Result<AppLockStatus, String> {
    let result = tauri::async_runtime::spawn_blocking(move || {
        let _guard = io_lock();
        let Some(file) = read_lock() else {
            return Ok(AppLockStatus::none());
        };
        if !verify_password_locked(&file, &current_password)? {
            return Err("当前密码不正确".to_string());
        }
        match fs::remove_file(lock_path()) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("关闭启动密码失败: {e}")),
        }
        RESTORE_LOCK_PENDING.store(false, Ordering::SeqCst);
        log::info!("[启动密码] 已关闭并清除密码");
        Ok(AppLockStatus::none())
    })
    .await
    .map_err(|e| format!("关闭启动密码任务异常: {e}"))?;
    if result.is_err() {
        tokio::time::sleep(std::time::Duration::from_millis(FAIL_DELAY_MS)).await;
    }
    result
}

/// 一键复制恢复码到系统剪贴板：走应用自己的 clipboard::set_clipboard（写入后记录
/// 自写入回声指纹，剪贴板监听不会把它收进剪贴板历史）。
#[tauri::command]
pub fn app_lock_copy_recovery(code: String) -> Result<(), String> {
    crate::clipboard::set_clipboard(&code, None)
}

/// 主窗从「隐藏到托盘 / 最小化」恢复时调用：开了「恢复时需要密码」就通知主窗前端上锁。
/// 前端收到 `app-lock-requested` 后显示全屏锁屏层（若已经锁着则无感，重复事件幂等）。
pub fn request_lock_on_restore(app: &AppHandle) {
    let Some(file) = read_lock() else { return };
    if !file.on_restore {
        return;
    }
    // 先落锁存位再发事件：事件可能因前端未挂载/竞态丢失，状态查询可以补锁。
    RESTORE_LOCK_PENDING.store(true, Ordering::SeqCst);
    match app.emit_to("main", "app-lock-requested", ()) {
        Ok(()) => log::info!("[启动密码] 已请求锁屏（从隐藏/最小化恢复）"),
        Err(e) => log::warn!("[启动密码] 发送锁屏请求失败: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_length_is_validated() {
        assert!(validate_password("abc").is_err());
        assert!(validate_password("abcd").is_ok());
        assert!(validate_password(&"x".repeat(65)).is_err());
    }

    #[test]
    fn recovery_code_is_normalized() {
        assert_eq!(normalize_recovery(" abcd-efgh 1234 "), "ABCDEFGH1234");
        assert_eq!(normalize_recovery("abcd"), normalize_recovery("A-B-C-D"));
    }

    #[test]
    fn recovery_code_format_is_four_groups_of_four() {
        let raw = generate_recovery_code().unwrap();
        assert_eq!(raw.len(), RECOVERY_CHARS);
        let code = format_recovery(&raw);
        let groups: Vec<&str> = code.split('-').collect();
        assert_eq!(groups.len(), 4);
        assert!(groups.iter().all(|g| g.len() == 4));
        assert!(groups
            .iter()
            .flat_map(|g| g.chars())
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()));
    }

    #[test]
    fn custom_recovery_code_is_validated_and_normalized() {
        assert_eq!(
            normalize_custom_recovery("my-recovery-code").unwrap(),
            "MYRECOVERYCODE"
        );
        assert!(normalize_custom_recovery("short").is_err());
        assert!(normalize_custom_recovery("有中文的恢复码").is_err());
        assert!(normalize_custom_recovery(&"a".repeat(33)).is_err());
        let (file, code) =
            make_lock("correct horse", true, false, Some("my-recovery-code")).unwrap();
        assert_eq!(code, "MYRE-COVE-RYCO-DE");
        assert!(verify_recovery_locked(&file, "my recovery code").unwrap());
        assert!(verify_recovery_locked(&file, "MYRECOVERYCODE").unwrap());
        assert!(!verify_recovery_locked(&file, "wrong-recovery").unwrap());
    }

    #[test]
    fn password_and_recovery_hashes_verify() {
        let (file, code) = make_lock("correct horse", true, false, None).unwrap();
        assert!(verify_password_locked(&file, "correct horse").unwrap());
        assert!(!verify_password_locked(&file, "wrong horse").unwrap());
        assert!(verify_recovery_locked(&file, &code).unwrap());
        assert!(verify_recovery_locked(&file, &code.to_lowercase()).unwrap());
        assert!(!verify_recovery_locked(&file, "AAAA-BBBB-CCCC-DDDD").unwrap());
        // 哈希里不能出现明文
        assert!(!file.hash.contains("correct horse"));
        assert!(!file.recovery_hash.contains(&code));
    }
}
