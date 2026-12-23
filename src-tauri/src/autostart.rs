//! 开机自启动管理：登录时静默拉起（主窗不弹出、直接驻留托盘）。
//!
//! 各平台落地方式：
//!   - Windows：注册表 `HKCU\…\Run` 键。历史版本曾提供「计划任务 + 最高权限」的
//!     管理员启动模式；因 Windows UIPI 隔离，管理员权限进程无法从资源管理器接收
//!     文件拖放（速达拖拽导入失效），该模式已移除。`apply` 时会顺带清理旧版残留
//!     的计划任务。
//!   - macOS：用户级 LaunchAgent（`~/Library/LaunchAgents/<label>.plist`，`RunAtLoad`）。
//!     走 `/usr/bin/open -a <bundle>` 拉起，交给 LaunchServices 正常启动（Dock 图标、
//!     TCC 归因都正确），而不是直接执行包内二进制。

use std::process::Command;
#[cfg(target_os = "windows")]
use crate::process::NoConsoleWindow;

/// 自启动在命令行里追加的隐藏启动参数（主窗不弹出、直接驻留托盘）
pub const HIDDEN_ARG: &str = "--autostart-hidden";

/// 判断本次进程是否由自启动拉起（命令行含 HIDDEN_ARG）。
/// 供前端决定是否主动显示主窗口：自启动时不打扰用户，直接驻留托盘。
pub fn is_hidden_launch() -> bool {
    std::env::args().any(|a| a == HIDDEN_ARG)
}

// ---- Windows 常量 ----
/// Run 子键（相对 HKCU，winreg 用；HKCU\Software\Microsoft\Windows\CurrentVersion\Run）
#[cfg(target_os = "windows")]
const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
#[cfg(target_os = "windows")]
const RUN_VALUE_NAME: &str = "x-hub";
/// 旧版管理员自启动注册的计划任务名（仅用于清理，不再创建）
#[cfg(target_os = "windows")]
const LEGACY_TASK_NAME: &str = "x-hub-autostart";
/// 任务管理器「启动」/ 安全软件禁用某启动项时写的标记子键：值首字节 0x03=禁用，0x02=启用。
/// 删除该值即回落到默认「启用」。Run 键在、但这里被置 0x03 → 登录时 Explorer 静默跳过。
#[cfg(target_os = "windows")]
const APPROVED_SUBKEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";

#[cfg(target_os = "windows")]
fn hkcu() -> winreg::RegKey {
    use winreg::enums::HKEY_CURRENT_USER;
    winreg::RegKey::predef(HKEY_CURRENT_USER)
}

/// 当前 exe 的完整路径（Run 键需要绝对路径）
#[cfg(target_os = "windows")]
fn exe_path() -> String {
    std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// 自启动命令行：`"C:\...\x-hub.exe" --autostart-hidden`
#[cfg(target_os = "windows")]
fn launch_command_line() -> String {
    format!("\"{}\" {}", exe_path(), HIDDEN_ARG)
}

// ---------- 普通模式：注册表 Run 键 ----------

#[cfg(target_os = "windows")]
fn write_run_key() -> Result<(), String> {
    use winreg::enums::KEY_SET_VALUE;
    let key = hkcu()
        .create_subkey_with_flags(RUN_SUBKEY, KEY_SET_VALUE)
        .map_err(|e| format!("打开 Run 项失败: {e}"))?
        .0;
    key.set_value(RUN_VALUE_NAME, &launch_command_line())
        .map_err(|e| format!("写入 Run 键失败: {e}"))?;
    log::info!("已写入开机自启动 Run 键");
    Ok(())
}

#[cfg(target_os = "windows")]
fn remove_run_key() {
    use winreg::enums::KEY_SET_VALUE;
    if let Ok(key) = hkcu().open_subkey_with_flags(RUN_SUBKEY, KEY_SET_VALUE) {
        let _ = key.delete_value(RUN_VALUE_NAME);
    }
}

/// 读取 Run 键里登记的启动命令行；键不存在/读不到返回 None（winreg 按 UTF-16 正确解码，兼容非 ASCII 路径）。
#[cfg(target_os = "windows")]
fn read_run_command() -> Option<String> {
    let key = hkcu().open_subkey(RUN_SUBKEY).ok()?;
    key.get_value::<String, _>(RUN_VALUE_NAME).ok()
}

/// 从启动命令行取出 exe 路径（剥外层引号与后续参数）。
#[cfg(target_os = "windows")]
fn exe_path_from_command(cmd_line: &str) -> Option<&str> {
    let s = cmd_line.trim();
    if let Some(rest) = s.strip_prefix('"') {
        let end = rest.find('"')?;
        Some(rest[..end].trim())
    } else {
        // 本程序写入始终带引号；无引号仅兜底解析第三方/手工写入的项
        s.split_whitespace().next()
    }
}

/// 当前 exe 是否就是 Run 键指向的那个路径（大小写不敏感）。
#[cfg(target_os = "windows")]
fn run_path_matches_current() -> bool {
    let Some(cmd) = read_run_command() else {
        return false;
    };
    let Some(reg_exe) = exe_path_from_command(&cmd) else {
        return false;
    };
    let cur = exe_path();
    !cur.is_empty() && reg_exe.eq_ignore_ascii_case(cur.as_str())
}

/// 是否被系统/安全软件在启动项里禁用（StartupApproved\Run 首字节 0x03）。
#[cfg(target_os = "windows")]
fn is_os_disabled() -> bool {
    let Ok(key) = hkcu().open_subkey(APPROVED_SUBKEY) else {
        return false;
    };
    match key.get_raw_value(RUN_VALUE_NAME) {
        Ok(rv) => rv.bytes.first().copied() == Some(0x03),
        Err(_) => false,
    }
}

/// 清除禁用标记：删掉 StartupApproved\Run 下对应值，Explorer 按默认「启用」处理。
#[cfg(target_os = "windows")]
fn clear_os_disabled() {
    use winreg::enums::KEY_SET_VALUE;
    if let Ok(key) = hkcu().open_subkey_with_flags(APPROVED_SUBKEY, KEY_SET_VALUE) {
        let _ = key.delete_value(RUN_VALUE_NAME);
    }
}

/// 探测真实自启动状态：`(registered, os_disabled)`。
/// registered = Run 键存在且指向当前 exe；os_disabled = 被启动项禁用。
#[cfg(target_os = "windows")]
pub fn probe() -> (bool, bool) {
    (run_path_matches_current(), is_os_disabled())
}

#[cfg(target_os = "macos")]
pub fn probe() -> (bool, bool) {
    (launch_agent_matches_current(), launch_agent_disabled())
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
pub fn probe() -> (bool, bool) {
    (false, false)
}

/// 启动自愈：用户已开启自启动、但 Run 键缺失或指向别的路径（程序被移动/换目录/被清理工具删除）时，
/// 用当前 exe 重写 Run 键。只动 Run 键，不碰旧计划任务（避免每次启动弹 UAC）。
/// 返回是否做了修复。
#[cfg(target_os = "windows")]
pub fn ensure_registered() -> Result<bool, String> {
    if read_run_command().is_none() {
        write_run_key()?;
        log::info!("[自启动] 自愈：Run 键缺失，已按当前 exe 路径重写");
        return Ok(true);
    }
    if !run_path_matches_current() {
        write_run_key()?;
        log::info!("[自启动] 自愈：Run 键路径与当前 exe 不符，已重写");
        return Ok(true);
    }
    Ok(false)
}

// ---------- macOS：用户级 LaunchAgent ----------

/// LaunchAgent 标签（同时也是 plist 文件名）。沿用 master 既有 identifier
/// `com.xhub.app`（Windows 的 WebView2 user data dir 与旧残留清理都靠它）；
/// 清理时同时处理另一条实现用过的旧标签，见 [`LEGACY_LAUNCH_AGENT_LABELS`]。
#[cfg(target_os = "macos")]
const LAUNCH_AGENT_LABEL: &str = "com.xhub.app";

/// 历史/并存实现用过的其他标签：关闭自启动或重新登记时一并清理其 plist 与 launchd 注册，
/// 避免出现两份 LaunchAgent 同时拉起应用。
#[cfg(target_os = "macos")]
const LEGACY_LAUNCH_AGENT_LABELS: &[&str] = &["com.x-hub.desktop.autostart"];

/// 当前进程所在 `.app` 包路径（开发态直接跑 `target/debug/x-hub` 时为 None）。
#[cfg(target_os = "macos")]
fn app_bundle_path() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    crate::paths::macos_bundle_path(&exe)
}

/// 当前可执行文件绝对路径（开发态直接登记它）
#[cfg(target_os = "macos")]
fn exe_path() -> String {
    std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// 登录时实际执行的启动命令：`/usr/bin/open -a <bundle> --args --autostart-hidden`。
/// 交给 LaunchServices 而不是直接跑包内二进制——直接执行虽然能起来，但 Dock 图标、
/// 应用激活与 TCC 归因都不完整；`open` 的启动行为与用户双击完全一致。
#[cfg(target_os = "macos")]
fn program_arguments() -> Vec<String> {
    match app_bundle_path() {
        Some(bundle) => vec![
            "/usr/bin/open".to_string(),
            "-a".to_string(),
            bundle.to_string_lossy().into_owned(),
            "--args".to_string(),
            HIDDEN_ARG.to_string(),
        ],
        None => vec![exe_path(), HIDDEN_ARG.to_string()],
    }
}

/// `~/Library/LaunchAgents/<label>.plist`
#[cfg(target_os = "macos")]
fn launch_agent_file_for(label: &str) -> Option<std::path::PathBuf> {
    Some(
        dirs::home_dir()?
            .join("Library")
            .join("LaunchAgents")
            .join(format!("{label}.plist")),
    )
}

#[cfg(target_os = "macos")]
fn launch_agent_file() -> Option<std::path::PathBuf> {
    launch_agent_file_for(LAUNCH_AGENT_LABEL)
}

/// XML 文本转义（plist 里 `<string>` 的内容）
#[cfg(target_os = "macos")]
fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// LaunchAgent plist 全文（纯函数，便于单测锁格式）。
///
/// `LimitLoadToSessionType=Aqua` 限定只在图形登录会话加载（不跟 ssh/后台会话一起拉起）；
/// `ProcessType=Interactive` 让系统按交互类进程调度，避免被降级节流。
#[cfg(target_os = "macos")]
fn launch_agent_plist(args: &[String]) -> String {
    let mut items = String::new();
    for a in args {
        items.push_str(&format!("        <string>{}</string>\n", xml_escape(a)));
    }
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{label}</string>
    <key>ProgramArguments</key>
    <array>
{items}    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <false/>
    <key>ProcessType</key>
    <string>Interactive</string>
    <key>LimitLoadToSessionType</key>
    <string>Aqua</string>
</dict>
</plist>
"#,
        label = LAUNCH_AGENT_LABEL,
        items = items
    )
}

/// 写 plist（先建 `~/Library/LaunchAgents`，再原子写入）
#[cfg(target_os = "macos")]
fn write_launch_agent() -> Result<(), String> {
    let file = launch_agent_file().ok_or("无法定位用户主目录")?;
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建 LaunchAgents 目录失败: {e}"))?;
    }
    let tmp = file.with_extension("plist.tmp");
    std::fs::write(&tmp, launch_agent_plist(&program_arguments()))
        .map_err(|e| format!("写入 LaunchAgent 失败: {e}"))?;
    std::fs::rename(&tmp, &file).map_err(|e| format!("落盘 LaunchAgent 失败: {e}"))?;
    log::info!("已写入登录自启动 LaunchAgent: {}", file.display());
    Ok(())
}

/// 把当前 agent 注册进 launchd（登录时的 RunAtLoad 不依赖这一步，这步只让开关「立即生效」）。
#[cfg(target_os = "macos")]
fn load_launch_agent() {
    let Some(file) = launch_agent_file() else { return };
    let uid = unsafe { libc::getuid() };
    // 旧 job 已加载时 bootstrap 会失败（应用被拖动/重装后路径自愈、开关立刻生效都走这里）：
    // 先 bootout 再 bootstrap（首次启用时本就无 job，bootout 失败无害）。
    let _ = Command::new("launchctl")
        .args(["bootout", &format!("gui/{uid}/{LAUNCH_AGENT_LABEL}")])
        .status();
    // 现代写法：bootstrap gui/<uid> <plist>；老系统（<10.11）只认 load。
    let ok = Command::new("launchctl")
        .args(["bootstrap", &format!("gui/{uid}"), &file.to_string_lossy()])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok {
        let _ = Command::new("launchctl")
            .args(["load", "-w", &file.to_string_lossy()])
            .status();
        log::debug!("launchctl bootstrap 失败，已回退 launchctl load -w");
    }
}

/// 从 launchd 注销并从磁盘删除 agent（关闭自启动 / 重装前清理）。
/// 同时清理另一条实现留下的旧标签 plist，避免两份 LaunchAgent 并存。
#[cfg(target_os = "macos")]
fn remove_launch_agent() {
    let uid = unsafe { libc::getuid() };
    for label in std::iter::once(LAUNCH_AGENT_LABEL).chain(LEGACY_LAUNCH_AGENT_LABELS.iter().copied()) {
        let _ = Command::new("launchctl")
            .args(["bootout", &format!("gui/{uid}/{label}")])
            .status();
        if let Some(file) = launch_agent_file_for(label) {
            if file.exists() {
                let _ = std::fs::remove_file(&file);
                log::info!("已移除登录自启动 LaunchAgent: {}", file.display());
            }
        }
    }
}

/// plist 是否已存在且指向当前安装形态（用于自愈判定）。
#[cfg(target_os = "macos")]
fn launch_agent_matches_current() -> bool {
    let Some(file) = launch_agent_file() else {
        return false;
    };
    let Ok(content) = std::fs::read_to_string(&file) else {
        return false;
    };
    // 只看 ProgramArguments 块里是否**逐字**包含当前期望的每个参数。不能全篇 contains 路径：
    // 旧版「直接跑 Contents/MacOS/x-hub」的 plist 也包含 bundle 路径子串，会被误判为「已匹配」
    // 而不重写成 open -a 形式。
    let Some(pos) = content.find("<key>ProgramArguments</key>") else {
        return false;
    };
    let rest = &content[pos..];
    let Some(end) = rest.find("</array>") else {
        return false;
    };
    let block = &rest[..end];
    let args = program_arguments();
    !args.is_empty()
        && args
            .iter()
            .all(|a| block.contains(&format!("<string>{}</string>", xml_escape(a))))
}

/// 是否被用户/系统在登录项里禁用（`launchctl disable` 会记在 print-disabled 里）。
#[cfg(target_os = "macos")]
fn launch_agent_disabled() -> bool {
    let uid = unsafe { libc::getuid() };
    let Ok(out) = Command::new("launchctl")
        .args(["print-disabled", &format!("gui/{uid}")])
        .output()
    else {
        return false;
    };
    let text = String::from_utf8_lossy(&out.stdout);
    // 只看当前 label：旧标签的禁用记录在 bootout 后仍持久存在，会让我们永远显示「已禁用」。
    text.lines().any(|l| {
        l.contains(LAUNCH_AGENT_LABEL)
            && l.split("=>").nth(1).map(|v| v.trim() == "true").unwrap_or(false)
    })
}

/// 启动自愈（macOS）：用户开着自启动但 plist 丢失/指向旧安装位置（应用被拖动、重装）时重写。
#[cfg(target_os = "macos")]
pub fn ensure_registered() -> Result<bool, String> {
    if !launch_agent_matches_current() {
        write_launch_agent()?;
        load_launch_agent();
        log::info!("[自启动] 自愈：LaunchAgent 缺失或指向旧位置，已按当前安装路径重写");
        return Ok(true);
    }
    Ok(false)
}

#[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
pub fn ensure_registered() -> Result<bool, String> {
    Ok(false)
}

// ---------- 旧版管理员模式残留清理 ----------

/// 隐藏控制台地运行一行 cmd 命令，返回是否成功
#[cfg(target_os = "windows")]
fn run_cmd_line(line: &str) -> bool {
    let mut cmd = Command::new("cmd");
    cmd.args(["/C", line]);
    cmd.no_console_window();
    cmd.status().map(|s| s.success()).unwrap_or(false)
}

/// 提权运行临时 bat（触发一次 UAC 授权），等待完成
#[cfg(target_os = "windows")]
fn run_bat_elevated(bat_path: &std::path::Path, log_tag: &str) -> bool {
    let script = format!(
        "Start-Process -Wait -Verb RunAs -WindowStyle Hidden -FilePath \"{}\"",
        bat_path.to_string_lossy()
    );
    let mut cmd = Command::new("powershell");
    cmd.args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &script]);
    cmd.no_console_window();
    let ok = cmd.status().map(|s| s.success()).unwrap_or(false);
    if ok {
        log::info!("[自启动] {} 提权操作完成", log_tag);
    } else {
        log::warn!("[自启动] {} 提权操作被取消或失败", log_tag);
    }
    ok
}

/// 旧版最高权限计划任务是否仍存在（schtasks /Query 退出码 0 表示存在）
#[cfg(target_os = "windows")]
fn legacy_task_exists() -> bool {
    let mut cmd = Command::new("schtasks");
    cmd.args(["/Query", "/TN", LEGACY_TASK_NAME]);
    cmd.no_console_window();
    cmd.status().map(|s| s.success()).unwrap_or(false)
}

/// 清理旧版管理员自启动残留的计划任务（最高权限任务普通权限删不动时走一次 UAC 授权）
#[cfg(target_os = "windows")]
fn remove_legacy_task() {
    if !legacy_task_exists() {
        return;
    }
    let line = format!("schtasks /Delete /TN \"{}\" /F", LEGACY_TASK_NAME);
    if run_cmd_line(&line) {
        log::info!("[自启动] 已清理旧版管理员自启动计划任务");
        return;
    }
    let bat = std::env::temp_dir().join("x-hub-autostart-task-del.bat");
    if std::fs::write(&bat, &line).is_ok() && run_bat_elevated(&bat, "清理旧版自启动任务") {
        log::info!("[自启动] 已通过 UAC 授权清理旧版管理员自启动计划任务");
    }
    let _ = std::fs::remove_file(&bat);
}

// ---------- 对外接口 ----------

/// 应用自启动开关：先清掉已有注册（Run 键 + 旧版任务残留），启用时写入 Run 键。
pub fn apply(enabled: bool) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        remove_run_key();
        remove_legacy_task();
        if enabled {
            write_run_key()?;
            // 重新启用时清掉「任务管理器/安全软件把本项置为禁用」的标记：Run 键在但被禁用时，
            // 登录仍不会拉起——正是「明明开了自启动、重启却没自启」的典型成因。
            clear_os_disabled();
        }
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        // 先无条件注销 + 删文件：开关切换、应用被移动后重新登记都走同一条幂等路径
        remove_launch_agent();
        if enabled {
            write_launch_agent()?;
            load_launch_agent();
        }
        Ok(())
    }
    // 其余平台：自启动仅支持当前平台时返回错误提示
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let _ = enabled;
        Err("当前平台不支持开机自启动".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_command_line_contains_hidden() {
        // 命令行必须始终带隐藏参数（自启动时不打扰用户，驻留托盘）
        #[cfg(target_os = "windows")]
        {
            let cli = launch_command_line();
            assert!(cli.contains(HIDDEN_ARG));
            // 路径带空格时必须有引号包裹
            assert!(cli.starts_with('"'));
        }
    }

    /// macOS：plist 必须带隐藏参数、RunAtLoad 与 Aqua 会话限制，且路径做 XML 转义
    #[cfg(target_os = "macos")]
    #[test]
    fn launch_agent_plist_has_hidden_arg_and_escapes_paths() {
        let args = vec![
            "/usr/bin/open".to_string(),
            "-a".to_string(),
            "/Applications/A & B.app".to_string(),
            "--args".to_string(),
            HIDDEN_ARG.to_string(),
        ];
        let plist = launch_agent_plist(&args);
        assert!(plist.contains("<key>RunAtLoad</key>"));
        assert!(plist.contains("<key>Label</key>"));
        assert!(plist.contains(LAUNCH_AGENT_LABEL));
        assert!(plist.contains(HIDDEN_ARG));
        assert!(plist.contains("Aqua"));
        // 路径里的 & 必须转义，否则 plist 无法解析
        assert!(plist.contains("A &amp; B.app"));
        assert!(!plist.contains("A & B.app"));
    }

    // 注意：不要在测试里调用 apply()——它会真实操作系统注册表、计划任务与 LaunchAgent，
    // cargo test 会把本机已注册的自启动项删掉。
}
