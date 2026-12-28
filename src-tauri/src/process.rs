use std::process::Command;

/// 让子进程不弹控制台窗口（链式：`Command::new("x").no_console_window()`）。
///
/// 宿主是 GUI 子系统进程（`main.rs` 的 `windows_subsystem = "windows"`），自身没有控制台；
/// 此时拉起控制台子系统程序（`node.exe` / `cmd` / `powershell` / `netsh` / `reg`）若不带
/// `CREATE_NO_WINDOW`，Windows 会**为子进程新建一个控制台窗口**——表现为「闪一下黑窗」。
///
/// **全工程唯一实现**：`autostart` / `runtime` / `service` / `commands` 都从这里取，
/// 新增子进程调用点直接挂 `.no_console_window()`，不要再抄一份 `creation_flags(0x08000000)`。
pub(crate) trait NoConsoleWindow {
    fn no_console_window(&mut self) -> &mut Self;
}

#[cfg(target_os = "windows")]
impl NoConsoleWindow for Command {
    fn no_console_window(&mut self) -> &mut Self {
        use std::os::windows::process::CommandExt;
        self.creation_flags(0x08000000) // CREATE_NO_WINDOW
    }
}

#[cfg(not(target_os = "windows"))]
impl NoConsoleWindow for Command {
    fn no_console_window(&mut self) -> &mut Self {
        self
    }
}

/// 是否为 MSIX/Store 打包应用目标：`shell:AppsFolder\<AUMID>`（AUMID = 包系列名!应用 ID）。
/// 大小写不敏感、允许首尾空白；前缀后必须还有内容（空 AUMID 判否，交给普通路径报错）。
/// 打包应用装在受保护的 WindowsApps 下且路径带版本号，唯一稳定的引用形态就是 AUMID。
pub fn is_shell_app_target(target: &str) -> bool {
    const NEEDLE: &str = "shell:appsfolder\\";
    let trimmed = target.trim();
    trimmed.len() > NEEDLE.len() && trimmed.to_ascii_lowercase().starts_with(NEEDLE)
}

/// 从 shell: 目标里拆出 (PackageFamilyName, Application Id)（纯函数，供取图标源用）。
/// 仅在 [`is_shell_app_target`] 命中后调用才有意义；前缀是纯 ASCII，可安全按字节下标切片。
#[cfg(target_os = "windows")]
pub(crate) fn split_shell_aumid(target: &str) -> Option<(&str, &str)> {
    const NEEDLE: &str = "shell:appsfolder\\";
    let trimmed = target.trim();
    trimmed
        .to_ascii_lowercase()
        .strip_prefix(NEEDLE)
        .map(|_| &trimmed[NEEDLE.len()..])?
        .split_once('!')
}

/// 目标是否「像本地文件路径」（含路径分隔符）。用于区分磁盘上的程序路径与
/// 交给 cmd / PATH 解析的裸命令名（如 `notepad`）。
fn looks_like_file_path(path: &str) -> bool {
    let p = path.trim();
    !p.is_empty() && (p.contains('\\') || p.contains('/'))
}

/// macOS：目标是否为 `.app` 应用包（启动单元是包本身，不是包内二进制）。
#[cfg(target_os = "macos")]
fn is_app_bundle(path: &str) -> bool {
    std::path::Path::new(path.trim())
        .extension()
        .map(|e| e.eq_ignore_ascii_case("app"))
        .unwrap_or(false)
}

/// macOS：文件是否带可执行位（`chmod +x`）。没可执行位的脚本/binary 直接 spawn 会
/// 报 `Permission denied`，交给 LaunchServices 用关联程序打开才有意义。
#[cfg(target_os = "macos")]
fn is_executable(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|m| m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// macOS：`open -a <包> [--args ...]` 启动应用包。
///
/// 与双击完全同路径：LaunchServices 负责单实例复用（已在运行则激活现有窗口）、
/// Dock 图标与应用激活。失败时把退出码带出来，便于前端提示「应用已删除」。
#[cfg(target_os = "macos")]
fn open_app_bundle(app: &str, args: &[String], new_instance: bool) -> Result<(), String> {
    let mut cmd = Command::new("/usr/bin/open");
    // -n：即使该应用已运行也开一个新实例（issue #64「允许多开」）；
    // 不加时 LaunchServices 会把请求交给已运行实例（单开的默认行为）。
    if new_instance {
        cmd.arg("-n");
    }
    cmd.args(["-a", app]);
    if !args.is_empty() {
        cmd.arg("--args");
        cmd.args(args);
    }
    match cmd.status() {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(format!(
            "启动应用失败「{}」: open 退出码 {}",
            app,
            s.code().unwrap_or(-1)
        )),
        Err(e) => Err(format!("启动应用失败「{}」: {}", app, e)),
    }
}

/// macOS：交给 LaunchServices 用默认关联程序打开（文件/目录/URL）。
#[cfg(target_os = "macos")]
fn open_via_launch_services(target: &str, args: &[String]) -> Result<(), String> {
    let mut cmd = Command::new("/usr/bin/open");
    cmd.arg(target);
    if !args.is_empty() {
        cmd.arg("--args");
        cmd.args(args);
    }
    match cmd.status() {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(format!(
            "打开失败「{}」: open 退出码 {}",
            target,
            s.code().unwrap_or(-1)
        )),
        Err(e) => Err(format!("打开失败「{}」: {}", target, e)),
    }
}

/// macOS：从 `.app` 包里解析主程序路径（Info.plist 的 `CFBundleExecutable`）。
///
/// 提权启动时必须以 root 跑真实二进制：直接 `do shell script open -a ...` 会让 GUI
/// 以 root 起，Dock/TCC 归因错乱。plutil 是系统自带工具，读 plist 比手写 XML 解析可靠。
#[cfg(target_os = "macos")]
fn bundle_executable(bundle: &str) -> Option<std::path::PathBuf> {
    let plist = std::path::Path::new(bundle).join("Contents/Info.plist");
    let out = Command::new("/usr/bin/plutil")
        .args(["-convert", "json", "-o", "-"])
        .arg(&plist)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    let exe = json.get("CFBundleExecutable")?.as_str()?;
    let path = std::path::Path::new(bundle).join("Contents/MacOS").join(exe);
    path.is_file().then_some(path)
}

/// POSIX shell 单引号引用（提权命令串拼接用）
#[cfg(target_os = "macos")]
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// AppleScript 字符串字面量转义（用在 `do shell script "..."` 里）
#[cfg(target_os = "macos")]
fn escape_for_applescript(s: &str) -> String {
    s.replace('\\', r"\\").replace('"', "\\\"")
}

/// macOS：启动入口。三分支——`.app` 包 / 磁盘文件 / 裸应用名。
///
/// 与 Windows 的差异：macOS 的可启动单元是 `.app` 包（目录），没有 `.exe`；
/// 也没有 `cmd /C` 这种「命令行走 PATH」的兜底，裸名字按**应用名**交给
/// `open -a`（`code`、`Sublime Text` 这类都是合法引用），失败再按 PATH 找命令。
#[cfg(target_os = "macos")]
pub fn launch_program(path: &str, args: Option<&str>, new_instance: bool) -> Result<(), String> {
    let raw = path.trim();
    if raw.is_empty() {
        return Err("启动目标为空".to_string());
    }
    let arg_list = args.map(split_args).unwrap_or_default();
    let target = std::path::Path::new(raw);

    // 1) 应用包：存在性先查，再交给 LaunchServices（默认激活已运行实例；new_instance 时加 -n）
    if is_app_bundle(raw) {
        if !target.exists() {
            return Err(format!(
                "TARGET_NOT_FOUND: 找不到对应应用「{}」（可能已卸载或移动）",
                raw
            ));
        }
        return open_app_bundle(raw, &arg_list, new_instance);
    }

    // 2) 磁盘路径
    if looks_like_file_path(raw) {
        if !target.exists() {
            return Err(format!(
                "TARGET_NOT_FOUND: 找不到对应程序「{}」（可能已卸载或移动）",
                raw
            ));
        }
        if target.is_file() && is_executable(target) {
            let mut cmd = Command::new(target);
            if let Some(dir) = target.parent() {
                cmd.current_dir(dir);
            }
            cmd.args(&arg_list);
            return match cmd.spawn() {
                Ok(child) => {
                    reap_child(child);
                    Ok(())
                }
                Err(e) => Err(format!("启动程序失败「{}」: {}", raw, e)),
            };
        }
        // 目录（非 .app）/无可执行位的文件：用默认关联程序打开
        return open_via_launch_services(raw, &arg_list);
    }

    // 3) 裸名字：优先按应用名，其次按 PATH 里的命令
    let mut as_app = Command::new("/usr/bin/open");
    if new_instance {
        as_app.arg("-n");
    }
    as_app.args(["-a", raw]);
    if !arg_list.is_empty() {
        as_app.arg("--args").args(&arg_list);
    }
    if matches!(as_app.status(), Ok(s) if s.success()) {
        return Ok(());
    }
    let mut cmd = Command::new(raw);
    cmd.args(&arg_list);
    match cmd.spawn() {
        Ok(child) => {
            reap_child(child);
            Ok(())
        }
        Err(e) => Err(format!("启动失败「{}」: {}", raw, e)),
    }
}

#[cfg(not(target_os = "macos"))]
pub fn launch_program(path: &str, args: Option<&str>, _new_instance: bool) -> Result<(), String> {
    // MSIX/Store 打包应用（issue #20/#32）：shell:AppsFolder\<AUMID> 不是磁盘文件，
    // 走 cmd /C 会「假成功」——cmd 报「不是内部或外部命令」但进程本身 spawn 成功，
    // 界面上什么也不发生。改 ShellExecuteExW 打开（带 SEE_MASK_FLAG_NO_UI，AUMID
    // 无效时报错给我们而非弹系统错误框），等同开始菜单点击；打包应用已运行时系统
    // 自动切回已有窗口，无需 activate_existing 调度。AUMID 无传参语义，args 忽略。
    #[cfg(target_os = "windows")]
    if is_shell_app_target(path) {
        if args.map(|a| !a.trim().is_empty()).unwrap_or(false) {
            log::debug!("打包应用忽略启动参数: {path}");
        }
        return shell_execute_app(path.trim());
    }
    // 路径型目标先查存在性：走 cmd /C 时「文件不存在」只会出现在 cmd 自己的
    // stderr，父进程 spawn 照样成功 → 前端拿到 Ok、界面毫无反应（应用卸载后
    // 点速达图标即如此）。这里明确报 TARGET_NOT_FOUND，供前端提示「可删除」。
    if looks_like_file_path(path) && !std::path::Path::new(path.trim()).is_file() {
        return Err(format!(
            "TARGET_NOT_FOUND: 找不到对应程序「{}」（可能已卸载或移动）",
            path.trim()
        ));
    }
    let target = std::path::Path::new(path);
    // 非 Windows：`sh -c` 对不存在路径与 Windows cmd /C 一样「假成功」（spawn 成功、
    // 命令在 shell 内才失败），点错路径界面上毫无反应。对「单一路径形态」的目标
    // （无空白、含分隔符）先做存在性校验直接报错；带空白的 shell 片段（如
    // "python x.py"）与裸命令名（如 "code"，PATH 查找）保持 cmd /C 的等价能力
    // 照旧交 sh -c。
    #[cfg(not(target_os = "windows"))]
    if !target.exists() {
        let t = path.trim();
        if !t.is_empty() && !t.contains(char::is_whitespace) && (t.contains('/') || t.contains('\\')) {
            return Err(format!("启动程序失败「{path}」: 路径不存在"));
        }
    }
    let mut cmd = if target.is_file() {
        let mut c = Command::new(path);
        // 便携软件（如绿色版 exe）依赖同目录资源文件，工作目录设为 exe 所在目录
        if let Some(dir) = target.parent() {
            c.current_dir(dir);
        }
        // 宿主是 GUI 子系统进程（无控制台），直接启动 CLI 工具/bat 时若不指定
        // CREATE_NO_WINDOW，Windows 会为子进程新建控制台窗口（闪黑窗）
        c.no_console_window();
        c
    } else {
        #[cfg(target_os = "windows")]
        let mut c = Command::new("cmd");
        #[cfg(target_os = "windows")]
        {
            // 引号包裹路径，兼容含空格路径；隐藏控制台窗口
            c.arg("/C").arg(format!("\"{}\"", path));
            c.no_console_window();
        }
        #[cfg(not(target_os = "windows"))]
        let mut c = Command::new("sh");
        #[cfg(not(target_os = "windows"))]
        c.arg("-c").arg(path);
        c
    };
    if let Some(args) = args {
        if !args.trim().is_empty() {
            for arg in split_args(args) {
                cmd.arg(arg);
            }
        }
    }
    match cmd.spawn() {
        Ok(_) => Ok(()),
        // Windows 错误 740：程序需要管理员权限，自动请求 UAC 提权
        Err(e) if e.raw_os_error() == Some(740) => {
            log::warn!("程序需要管理员权限，请求 UAC 提权: {}", path);
            launch_elevated(path, args)
        }
        Err(e) => Err(format!("启动程序失败「{}」: {}", path, e)),
    }
}

/// 拆分「整行命令」：把第一段程序名/带引号路径与其余参数分开（issue #57 的
/// 单输入框兜底，如 `cmd /k ipconfig` → `cmd` + `/k ipconfig`）。其余文本原样保留，
/// 不解释引号、管道等 shell 语法——它们随后原样交给目标程序/系统 Shell。
#[cfg(target_os = "windows")]
fn split_program_and_rest(input: &str) -> (String, Option<String>) {
    let s = input.trim();
    if let Some(rest) = s.strip_prefix('"') {
        if let Some(end) = rest.find('"') {
            let program = &rest[..end];
            let after = rest[end + 1..].trim();
            return (
                program.to_string(),
                (!after.is_empty()).then(|| after.to_string()),
            );
        }
    }
    if let Some(idx) = s.find(char::is_whitespace) {
        let (program, rest) = s.split_at(idx);
        let rest = rest.trim();
        return (
            program.to_string(),
            (!rest.is_empty()).then(|| rest.to_string()),
        );
    }
    (s.to_string(), None)
}

/// 启动「命令」资源（issue #57）：仅 `is_command = true` 的 App 资源使用。
/// Windows 走 ShellExecuteExW（open），与 launch_program 的差别：
/// - `ncpa.cpl` / `services.msc` 按系统文件关联打开，不经过 cmd、不闪黑窗；
/// - `cmd` + `/k ipconfig`、`powershell` 等控制台程序正常弹出可见窗口（不再套
///   CREATE_NO_WINDOW 隐藏控制台）；
/// - 参数不做 shell 词法拆分，引号、空格、管道等原样传递。
/// 非 Windows 走 `sh -c "<命令> <参数>"`。
pub fn launch_command(command: &str, args: Option<&str>) -> Result<(), String> {
    let command = command.trim();
    if command.is_empty() {
        return Err("命令不能为空".into());
    }
    let explicit_args = args.map(str::trim).filter(|s| !s.is_empty());

    #[cfg(target_os = "windows")]
    {
        // 用户没填「参数」、而是把整条命令写进「命令」框（如 cmd /k ipconfig）：
        // 先拆第一段程序名与其余参数。完整带空格的本地路径若确实存在则不拆。
        let (program, params) = if explicit_args.is_none()
            && command.chars().any(char::is_whitespace)
            && !std::path::Path::new(command).is_file()
        {
            let (p, rest) = split_program_and_rest(command);
            (p, rest)
        } else {
            (command.to_string(), explicit_args.map(str::to_owned))
        };
        return shell_execute_command(&program, params.as_deref());
    }

    #[cfg(not(target_os = "windows"))]
    {
        let line = match explicit_args {
            Some(a) => format!("{command} {a}"),
            None => command.to_string(),
        };
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(line);
        let child = cmd
            .spawn()
            .map_err(|e| format!("启动命令失败「{}」: {}", command, e))?;
        reap_child(child);
        Ok(())
    }
}

/// ShellExecuteExW 打开命令/关联文件（见 launch_command）。失败时把 Windows
/// 错误码原样上抛；错误 2（ERROR_FILE_NOT_FOUND）给出更像「命令不存在」的说明。
#[cfg(target_os = "windows")]
fn shell_execute_command(command: &str, args: Option<&str>) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SHELLEXECUTEINFOW};
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let wide = |s: &str| -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    };
    let file = wide(command);
    let params = args.map(wide);
    let mut sei: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    sei.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    sei.fMask = SEE_MASK_FLAG_NO_UI;
    sei.lpFile = file.as_ptr();
    sei.lpParameters = params.as_ref().map(|p| p.as_ptr()).unwrap_or(std::ptr::null());
    sei.nShow = SW_SHOWNORMAL;
    // SAFETY: sei 已完整初始化，file/params 都是存活的 NUL 结尾宽字符缓冲
    if unsafe { ShellExecuteExW(&mut sei) } != 0 {
        return Ok(());
    }
    let err = unsafe { GetLastError() };
    if err == 2 {
        Err(format!(
            "找不到命令「{command}」（可能未安装或名称有误；系统内置命令请写成 cmd /c ...）"
        ))
    } else {
        Err(format!("启动命令「{command}」失败: 错误码 {err}"))
    }
}

/// 回收非 Windows 平台 `open` 等启动器子进程：只 spawn 不 wait 会留下僵尸进程
#[cfg(not(target_os = "windows"))]
fn reap_child(mut child: std::process::Child) {
    std::thread::spawn(move || {
        let _ = child.wait();
    });
}

/// ShellExecuteExW 打开 shell:AppsFolder\<AUMID>（Windows）。失败码如实上抛：
/// 错误 2 = ERROR_FILE_NOT_FOUND，即 AUMID 不存在/应用已卸载，可指引重新扫描。
#[cfg(target_os = "windows")]
fn shell_execute_app(target: &str) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SHELLEXECUTEINFOW};
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let file: Vec<u16> = std::ffi::OsStr::new(target)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut sei: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    sei.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    sei.fMask = SEE_MASK_FLAG_NO_UI;
    sei.lpFile = file.as_ptr();
    sei.nShow = SW_SHOWNORMAL;
    // SAFETY: sei 已完整初始化，lpFile 指向 NUL 结尾的缓冲
    if unsafe { ShellExecuteExW(&mut sei) } != 0 {
        Ok(())
    } else {
        let err = unsafe { GetLastError() };
        // ERROR_FILE_NOT_FOUND：AUMID 已不存在（应用卸载）。与路径型目标同一口径，
        // 让前端能提示「可以删除」，而不是只弹一句错误码。
        if err == 2 {
            return Err(format!(
                "TARGET_NOT_FOUND: 找不到对应应用「{target}」（可能已卸载或移动）"
            ));
        }
        Err(format!(
            "启动打包应用失败「{target}」: 错误码 {err}（应用可能已卸载或名称有误）"
        ))
    }
}

/// 以管理员权限启动（触发提权确认）。
/// 两条入口：launch_program 撞错误 740（Windows 程序清单要求提权）时的自动兜底，
/// 与 launch_resource_as_admin（速达右键「以管理员身份运行」）的用户显式提权。
///
/// Windows：PowerShell `Start-Process -Verb RunAs`（弹 UAC）。
/// macOS：`osascript` 的 `do shell script … with administrator privileges`（弹系统授权框）。
/// 以 root 跑的必须是真实二进制，故 `.app` 包先解析出包内主程序再执行。
#[cfg(target_os = "macos")]
pub(crate) fn launch_elevated(path: &str, args: Option<&str>) -> Result<(), String> {
    let target = if is_app_bundle(path) {
        bundle_executable(path)
            .map(|p| p.to_string_lossy().into_owned())
            .ok_or_else(|| format!("无法解析应用包主程序，不能提权启动「{}」", path))?
    } else {
        path.trim().to_string()
    };
    let mut cmdline = shell_quote(&target);
    if let Some(a) = args {
        if !a.trim().is_empty() {
            // 与 launch_program 同一口径：先按空白拆 argv，再逐个 shell 单引号引用。
            // 绝不能把 args 原样拼进命令行——`do shell script` 交给 `/bin/sh -c` 以
            // root 执行，`;`、`$(...)`、反引号等会被当成命令（args 可由扩展桥写入
            // 速达资源，属可注入面）。
            for arg in split_args(a) {
                cmdline.push(' ');
                cmdline.push_str(&shell_quote(&arg));
            }
        }
    }
    let script = format!(
        "do shell script \"{}\" with administrator privileges",
        escape_for_applescript(&cmdline)
    );
    match Command::new("/usr/bin/osascript")
        .args(["-e", &script])
        .spawn()
    {
        Ok(child) => {
            reap_child(child);
            Ok(())
        }
        Err(e) => Err(format!("提权启动失败「{}」: {}", path, e)),
    }
}

/// 以管理员权限启动（触发 UAC 提权确认）：PowerShell Start-Process -Verb RunAs。
/// 两条入口：launch_program 撞错误 740（程序清单要求提权）时的自动兜底，
/// 与 launch_resource_as_admin（速达右键「以管理员身份运行」）的用户显式提权。
#[cfg(not(target_os = "macos"))]
pub(crate) fn launch_elevated(path: &str, args: Option<&str>) -> Result<(), String> {
    let has_args = args.map(|a| !a.trim().is_empty()).unwrap_or(false);
    let script = if has_args {
        "Start-Process -FilePath $env:XHUB_PATH -ArgumentList $env:XHUB_ARGS -Verb RunAs"
    } else {
        "Start-Process -FilePath $env:XHUB_PATH -Verb RunAs"
    };
    let mut cmd = std::process::Command::new("powershell");
    cmd.args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", script])
        .env("XHUB_PATH", path);
    cmd.no_console_window();
    if has_args {
        cmd.env("XHUB_ARGS", args.unwrap_or(""));
    }
    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("提权启动失败「{}」: {}", path, e))
}

/// 引号感知的参数分割：`--dir "C:\My Apps"` 保持为一个参数
fn split_args(s: &str) -> Vec<String> {
    let mut result = Vec::new();
    let mut current = String::new();
    let mut in_quote = false;
    for c in s.chars() {
        match c {
            '"' => in_quote = !in_quote,
            ' ' | '\t' if !in_quote => {
                if !current.is_empty() {
                    result.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(c),
        }
    }
    if !current.is_empty() {
        result.push(current);
    }
    result
}

/// smb:// URL → Windows UNC 路径（纯函数）。非 smb 协议或无主机名返回 None。
/// 例：`smb://nas/media/docs/` → `\\nas\media\docs`
/// 仅 Windows 使用（mac/Linux 的 LaunchServices / xdg-open 原生认 smb:）。
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn smb_url_to_unc(url: &str) -> Option<String> {
    let rest = url.strip_prefix("smb://")?;
    let rest = rest.trim_end_matches('/');
    if rest.is_empty() {
        return None;
    }
    Some(format!("\\\\{}", rest.replace('/', "\\")))
}

pub fn open_url(url: &str) -> Result<(), String> {
    // smb://host/share/path → UNC \\host\share\path 交给资源管理器：Windows 不注册 smb:
    // 协议（ShellExecute 报「没有与之关联的应用」），网络共享的原生写法就是 UNC；
    // mac/Linux 的 LaunchServices / xdg-open 原生认 smb:，照常走 opener；
    // ftp/ftps/sftp 系协议系统有处理器（浏览器/资源管理器），照常走 opener
    #[cfg(target_os = "windows")]
    if let Some(unc) = smb_url_to_unc(url) {
        return open_path(&unc);
    }
    opener::open(url).map_err(|e| format!("打开链接失败: {}", e))
}

/// 用指定浏览器打开 URL（URL 仅放行 http/https，由调用方校验）
#[cfg(target_os = "windows")]
pub fn open_with_browser(browser_exe: &str, url: &str) -> Result<(), String> {
    let path = std::path::Path::new(browser_exe);
    if !path.is_file() {
        return Err(format!("浏览器不存在: {}", browser_exe));
    }
    // 浏览器已经在运行：先把它的窗口调度到前台。主流浏览器收到 URL 会复用现有实例、
    // 以新标签页打开，这里再置前一次，避免用户以为「点了没反应」。
    let _ = activate_existing(browser_exe);
    let mut cmd = Command::new(path);
    cmd.arg(url);
    cmd.no_console_window();
    match cmd.spawn() {
        Ok(_) => Ok(()),
        Err(e) => Err(format!("启动浏览器失败「{}」: {}", browser_exe, e)),
    }
}

/// 用指定浏览器打开 URL（browser_exe 必须存在；URL 仅放行 http/https，由调用方校验）
///
/// macOS 上 `browser_exe` 是 `.app` 包路径（或应用名，如 `Safari`），统一走
/// `open -a <浏览器> <url>`：浏览器已在运行时会开新标签并激活，不会另起实例。
#[cfg(target_os = "macos")]
pub fn open_with_browser(browser_exe: &str, url: &str) -> Result<(), String> {
    let app = browser_exe.trim();
    if app.is_empty() {
        return Err("未指定浏览器".to_string());
    }
    // 存的是包路径就校验存在性；存的是应用名（Safari 兜底项）交给 LaunchServices 解析
    if app.contains('/') && !std::path::Path::new(app).exists() {
        return Err(format!("浏览器不存在: {}", browser_exe));
    }
    match Command::new("/usr/bin/open")
        .args(["-a", app, url])
        .status()
    {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(format!(
            "启动浏览器失败「{}」: open 退出码 {}",
            browser_exe,
            s.code().unwrap_or(-1)
        )),
        Err(e) => Err(format!("启动浏览器失败「{}」: {}", browser_exe, e)),
    }
}

/// 用指定浏览器打开 URL（browser_exe 必须存在；URL 仅放行 http/https，由调用方校验）
/// Linux 等其余平台：浏览器是磁盘上的可执行文件（或目录），直接 spawn。
#[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
pub fn open_with_browser(browser_exe: &str, url: &str) -> Result<(), String> {
    let path = std::path::Path::new(browser_exe);
    if path.is_dir() {
        let mut cmd = Command::new("open");
        cmd.arg("-a").arg(path).arg(url);
        cmd.no_console_window();
        return match cmd.spawn() {
            Ok(child) => {
                reap_child(child);
                Ok(())
            }
            Err(e) => Err(format!("启动浏览器失败「{}」: {}", browser_exe, e)),
        };
    }
    if !path.is_file() {
        return Err(format!("浏览器不存在: {}", browser_exe));
    }
    let mut cmd = Command::new(path);
    cmd.arg(url);
    cmd.no_console_window();
    match cmd.spawn() {
        Ok(child) => {
            reap_child(child);
            Ok(())
        }
        Err(e) => Err(format!("启动浏览器失败「{}」: {}", browser_exe, e)),
    }
}

/// 若已有与 `exe_path` 同名的进程在运行，把它的顶层窗口还原并调度到前台，返回 true。
///
/// 用途：速达里点击一个**已经在运行**的应用/浏览器时，不再拉起第二个实例（很多程序不自己
/// 复用实例，会再开一个窗口/进程），而是把已有窗口直接拉出来。
///
/// **只处理「可见或最小化」的窗口**。托盘隐藏的主窗口（微信/QQ 等点「关闭」后）不能靠
/// 外部 `SW_SHOW` 拉起——应用内部仍认为窗口是隐藏的：微信 4.x（Qt）拉起后点击无响应、
/// Electron 系（WorkBuddy）拉起后停留在隐藏前的最后一帧不再重绘（用户看到一片空白），
/// 且隐藏态进程里常并存带标题的大面积辅助窗（微信 `WxTrayIconMessageWindow`）极易选错。
/// 所以窗口全部隐藏时返回 false，调用方照常启动 exe——托盘类应用自带的单实例逻辑会把
/// 主窗正规地唤出来（微信/WorkBuddy 均实测通过）。
///
/// 只有「目标确实是一个可执行文件、且找得到一个像主窗口的可见顶层窗口」才返回 true；
/// 非 Windows 平台恒返回 false。
/// macOS：`.app` 包的「激活已运行实例」= `open -a <包>`（LaunchServices 单实例复用）。
/// 非应用包（普通可执行文件）macOS 没有等价的「找到同名进程并把窗口拉出来」稳定接口，
/// 返回 false 由调用方照常启动。
#[cfg(target_os = "macos")]
pub fn activate_existing(exe_path: &str) -> bool {
    if !is_app_bundle(exe_path) || !std::path::Path::new(exe_path).exists() {
        return false;
    }
    Command::new("/usr/bin/open")
        .args(["-a", exe_path])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[cfg(not(target_os = "macos"))]
pub fn activate_existing(exe_path: &str) -> bool {
    if !std::path::Path::new(exe_path).is_file() {
        return false;
    }
    match exe_file_name(exe_path) {
        Some(name) => activate_existing_by_name(&name),
        None => false,
    }
}

/// 取可执行文件名（按进程名匹配用；输入可以是完整路径）
/// macOS 的 activate_existing 走 `open -a`（不看进程名），仅单测用到本函数。
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn exe_file_name(path: &str) -> Option<String> {
    // 两种分隔符都要认（数据可从 Windows 同步而来，如速达资源）：Path::file_name
    // 只认本平台分隔符，macOS 上会把整串 "C:\…\chrome.exe" 当成文件名，
    // 进程名匹配就全废了。尾分隔符（"/usr/bin/"）与 Path 行为对齐取 "bin"。
    let trimmed = path.trim_end_matches(['/', '\\']);
    trimmed
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

#[cfg(target_os = "windows")]
fn activate_existing_by_name(exe_name: &str) -> bool {
    use sysinfo::{ProcessesToUpdate, System};

    // 同名进程可能有一堆（浏览器的渲染/GPU 子进程等）：先收集 PID，再看谁的窗口是主窗口
    let mut sys = System::new();
    sys.refresh_processes(ProcessesToUpdate::All, true);
    let self_pid = std::process::id();
    let mut pids: Vec<u32> = sys
        .processes()
        .iter()
        .filter(|(pid, p)| {
            pid.as_u32() != self_pid && p.name().to_string_lossy().eq_ignore_ascii_case(exe_name)
        })
        .map(|(pid, _)| pid.as_u32())
        .collect();
    pids.sort_unstable();
    pids.dedup();
    if pids.is_empty() {
        return false;
    }
    focus_windows_of(&pids)
}

/// 候选窗口判定（抽出为纯函数便于回归测试）：**可见**（含最小化——最小化窗口的
/// `WS_VISIBLE` 仍置位）+ 有标题 + 无 `WS_EX_NOACTIVATE` + 面积为正。
///
/// 隐藏窗口一律不是候选：托盘隐藏的主窗不能靠外部 `SW_SHOW` 拉起，应用内部仍认为
/// 窗口是隐藏的——微信 4.x（Qt）拉起后点击无响应，Electron 系（WorkBuddy）拉起后
/// 停留在隐藏前的最后一帧不再重绘（一片空白）；隐藏态还常并存带标题的大面积辅助窗
/// （微信 `WxTrayIconMessageWindow`，实测 1440×753 比真主窗还大），打分极易选错。
/// 隐藏态返回 false 让调用方重启 exe、走应用自带单实例的正规唤起路径（两例均实测通过）。
#[cfg(target_os = "windows")]
fn is_focus_candidate(visible: bool, title_len: i32, ex_style: u32, area: i64) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::WS_EX_NOACTIVATE;
    visible && title_len > 0 && ex_style & WS_EX_NOACTIVATE == 0 && area > 0
}

/// 在给定 PID 集合里挑一个**可见（含最小化）**的顶层主窗口并调度到前台。
///
/// 按候选判定 [`is_focus_candidate`] 过滤后打分：可见 ≫ 非工具窗口 ≫ 面积大。
/// 一个可见候选都没有（进程在跑但窗口全隐藏，典型如托盘挂后台）时返回 false，
/// 调用方照常启动 exe 让应用自己的单实例逻辑唤起主窗。
#[cfg(target_os = "windows")]
fn focus_windows_of(pids: &[u32]) -> bool {
    use windows_sys::core::BOOL;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, RECT, TRUE};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, EnumWindows, GetWindowLongW, GetWindowRect, GetWindowTextLengthW,
        GetWindowThreadProcessId, IsWindowVisible, SetForegroundWindow, ShowWindowAsync, GWL_EXSTYLE,
        SW_MINIMIZE, SW_RESTORE, SW_SHOW, WS_EX_TOOLWINDOW,
    };

    struct Ctx {
        pids: Vec<u32>,
        best: Option<(HWND, i64)>,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam as *mut Ctx);
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if !ctx.pids.contains(&pid) {
            return TRUE;
        }
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        if GetWindowRect(hwnd, &mut rect) == 0 {
            return TRUE;
        }
        let area = (rect.right - rect.left).max(0) as i64 * (rect.bottom - rect.top).max(0) as i64;
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if !is_focus_candidate(
            IsWindowVisible(hwnd) != 0,
            GetWindowTextLengthW(hwnd),
            ex_style,
            area,
        ) {
            return TRUE;
        }
        // 量级差保证优先级：非工具窗 > 工具窗 > 面积大（候选已全部可见，无需再加可见分）
        let mut score = area;
        if ex_style & WS_EX_TOOLWINDOW == 0 {
            score += 100_000_000;
        }
        if ctx.best.map_or(true, |(_, s)| score > s) {
            ctx.best = Some((hwnd, score));
        }
        TRUE
    }

    let mut ctx = Ctx {
        pids: pids.to_vec(),
        best: None,
    };
    unsafe {
        EnumWindows(Some(enum_proc), &mut ctx as *mut Ctx as LPARAM);
    }
    let Some((hwnd, _)) = ctx.best else {
        return false;
    };
    unsafe {
        // 最小化的窗口靠 SW_RESTORE 还原并激活（候选恒可见，SW_SHOW 只是防御性补一拍）。
        // ⚠️ 必须用 ShowWindowAsync：同步的 ShowWindow 会向目标窗口发窗口消息并等它处理，
        // 目标程序 UI 线程若卡死，会把调用线程一起拖住（2026-12-26 排查：这一路曾在主线程
        // 上被 `launch_resource` 触发，导致托盘/任务栏全部无响应）。ShowWindowAsync 只投递
        // 显示/还原请求、立刻返回；调用方本身也已移到后台线程（spawn_blocking）。
        ShowWindowAsync(hwnd, SW_SHOW);
        ShowWindowAsync(hwnd, SW_RESTORE);
        BringWindowToTop(hwnd);
        if SetForegroundWindow(hwnd) == 0 {
            // 非前台进程调用会被系统拒绝：最小化再还原一次是通行的绕行写法
            ShowWindowAsync(hwnd, SW_MINIMIZE);
            ShowWindowAsync(hwnd, SW_RESTORE);
            SetForegroundWindow(hwnd);
        }
    }
    true
}

#[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
fn activate_existing_by_name(_exe_name: &str) -> bool {
    false
}

/// 打开外部链接（仅供前端调用的安全命令：只放行 http/https，防止任意 scheme 注入）。
#[tauri::command]
pub fn open_external(url: String) -> Result<(), String> {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err("只能打开 http/https 链接".to_string());
    }
    open_url(&url)
}

/// 打开本地路径：文件用系统默认程序打开，文件夹由资源管理器/文件管理器打开
pub fn open_path(path: &str) -> Result<(), String> {
    let target = std::path::Path::new(path);
    if !target.exists() {
        // 明确报错而不是静默开错窗口：explorer 拿到残缺路径会回退打开「此电脑」，
        // 用户看到的是「点了没反应/开了个我的电脑」，完全无从排查
        return Err(format!("路径不存在: {path}"));
    }
    if target.is_dir() {
        #[cfg(target_os = "windows")]
        {
            // explorer 的参数按 Windows 规则解析：路径含空格时 Rust 会加引号包裹，
            // 尾部 `\` 会把收尾引号转义掉（`"C:\Program Files\xx\"` → 解析出
            // `C:\Program Files\xx"` 残缺路径），explorer 静默回退打开「此电脑」。
            // 先剥尾部分隔符再传（盘根 `C:\` 特判保留：剥成 `C:` explorer 会打开
            // 该盘的当前目录而非根目录）。无空格路径本不受影响，统一归一化无害。
            let normalized = normalize_dir_for_explorer(path);
            Command::new("explorer")
                .arg(normalized.as_ref())
                .spawn()
                .map_err(|e| format!("打开文件夹失败: {}", e))?;
            return Ok(());
        }
        #[cfg(not(target_os = "windows"))]
        {
            opener::open(path).map_err(|e| format!("打开文件夹失败: {}", e))?;
            return Ok(());
        }
    }
    opener::open(path).map_err(|e| format!("打开路径失败: {}", e))
}

/// 剥掉交给 explorer 的目录路径尾部分隔符（Windows）。
/// 盘根「C:\」是唯一必须保留尾部反斜杠的形式；其余一律剥掉，
/// 顺手把 `/` 结尾（用户手动粘贴正斜路径）也归一。
#[cfg(target_os = "windows")]
fn normalize_dir_for_explorer(path: &str) -> std::borrow::Cow<'_, str> {
    let trimmed = path.trim_end_matches(['\\', '/']);
    if trimmed.len() == path.len() {
        // 本就没有尾部分隔符：原样返回，零拷贝
        return std::borrow::Cow::Borrowed(path);
    }
    // 盘根「C:\」：剥成「C:」explorer 会打开该盘的当前目录而非根目录，必须保留
    let drive_root = trimmed.len() == 2 && trimmed.as_bytes()[1] == b':';
    if drive_root || trimmed.is_empty() {
        std::borrow::Cow::Borrowed(path)
    } else {
        std::borrow::Cow::Owned(trimmed.to_string())
    }
}

/// 在文件资源管理器中打开路径所在目录并选中该项（速达右键「打开文件所在位置」）。
/// 文件与文件夹通用：`explorer /select,<绝对路径>` 会打开其父目录并把该项高亮选中。
pub fn reveal_in_explorer(path: &str) -> Result<(), String> {
    if path.trim().is_empty() {
        return Err("路径为空".to_string());
    }
    let target = std::path::Path::new(path);
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        // /select 后面必须是绝对路径：相对路径由 explorer 按它自己的当前目录解析，会定位错。
        // canonicalize 失败（路径暂时不存在/权限）时退回原值，仍能打开所在目录。
        // canonicalize 给的是 `\\?\` verbatim 形式：Rust 自己的 fs 认，但交给外部进程不行——
        // explorer 的 /select 不剥该前缀，定位失败退回「文档」目录，故按约定 45 过
        // paths::simplify_path 归一（UNC 的 `\\?\UNC\` 也一并还原成 `\\server\share`）。
        let abs = std::fs::canonicalize(target)
            .map(|p| crate::paths::simplify_path(&p))
            .unwrap_or_else(|_| target.to_path_buf());
        // explorer 的 /select, 不按 CommandLineToArgvW 解析：路径含空格时若不加引号会被截断，
        // 定位失败即回退打开「文档」目录；而按常规交给 Rust 给整段参数加引号，又会把 `/select,`
        // 一起包进引号同样失效。故用 raw_arg 原样传入 `/select,"<绝对路径>"`（路径自带引号），
        // 含空格与不含空格两种路径都正确。
        Command::new("explorer")
            .raw_arg(explorer_select_arg(&abs))
            .spawn()
            .map_err(|e| format!("打开文件所在位置失败: {}", e))?;
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    {
        // Finder 的「显示在 Finder 中」：`open -R <路径>` 会打开父目录并选中该项。
        // 目标已不存在（被删）时退回打开父目录，避免「点了没反应」。
        let abs = std::fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf());
        if abs.exists() && !abs.is_dir() {
            let child = Command::new("/usr/bin/open")
                .arg("-R")
                .arg(&abs)
                .spawn()
                .map_err(|e| format!("在 Finder 中显示失败: {e}"))?;
            reap_child(child);
            return Ok(());
        }
        let dir = if abs.is_dir() {
            abs.clone()
        } else {
            abs.parent().unwrap_or(&abs).to_path_buf()
        };
        return opener::open(&dir).map_err(|e| format!("打开所在文件夹失败: {e}"));
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        // 其余平台无「选中」等价语义：退回打开其所在目录
        let dir = if target.is_dir() { target } else { target.parent().unwrap_or(target) };
        opener::open(dir).map_err(|e| format!("打开所在文件夹失败: {}", e))
    }
}

/// 构造 explorer「打开所在位置并选中」的参数串：`/select,"<绝对路径>"`。
/// 路径必须自带引号（原因见 `reveal_in_explorer` 注释），且调用侧须用 `raw_arg` 原样传入，
/// 不能再交给 Rust 自动转义——故抽成纯函数，便于回归测试引号格式。
#[cfg(target_os = "windows")]
fn explorer_select_arg(abs: &std::path::Path) -> String {
    format!("/select,\"{}\"", abs.display())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_nonexistent_program_returns_error() {
        // 路径型目标（含分隔符）先查存在性：不能再落到 cmd /C 的「假成功」，
        // 否则应用卸载后点速达图标毫无反应（本次修复的直接原因）。
        let err = launch_program("/nonexistent/path/xyz", None, false).unwrap_err();
        assert!(err.starts_with("TARGET_NOT_FOUND:"), "unexpected: {err}");
    }

    #[test]
    fn looks_like_file_path_distinguishes_bare_commands() {
        assert!(looks_like_file_path(r"C:\Program Files\App\app.exe"));
        assert!(looks_like_file_path("C:/Tools/app.exe"));
        assert!(looks_like_file_path(r"\\nas\share\app.exe"));
        assert!(looks_like_file_path(r".\app.exe"));
        // 裸命令名交给 cmd / PATH，不当作磁盘路径
        assert!(!looks_like_file_path("notepad"));
        assert!(!looks_like_file_path("notepad.exe"));
        assert!(!looks_like_file_path("  "));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn split_program_and_rest_handles_whole_command_line() {
        // issue #57：命令框里直接写整行时，第一段程序名与余下参数原样分开
        assert_eq!(
            split_program_and_rest("cmd /k ipconfig"),
            ("cmd".to_string(), Some("/k ipconfig".to_string()))
        );
        assert_eq!(
            split_program_and_rest("ncpa.cpl"),
            ("ncpa.cpl".to_string(), None)
        );
        // 带引号的含空格路径去引号；参数里的引号原样保留
        assert_eq!(
            split_program_and_rest(r#""C:\Program Files\App\app.exe" --flag "a b""#),
            (
                r"C:\Program Files\App\app.exe".to_string(),
                Some(r#"--flag "a b""#.to_string())
            )
        );
    }

    #[test]
    fn launch_command_rejects_empty_command() {
        assert!(launch_command("   ", None).is_err());
    }

    #[test]
    fn exe_file_name_extracts_basename() {
        assert_eq!(
            exe_file_name(r"C:\Program Files\Google\Chrome\Application\chrome.exe").as_deref(),
            Some("chrome.exe")
        );
        assert_eq!(exe_file_name("/usr/bin/firefox").as_deref(), Some("firefox"));
        assert_eq!(exe_file_name("chrome.exe").as_deref(), Some("chrome.exe"));
        assert_eq!(exe_file_name(""), None);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn explorer_select_arg_quotes_path_with_spaces() {
        // 含空格路径必须整体加引号（explorer 不按常规 argv 解析），否则会被截断定位到「文档」
        assert_eq!(
            explorer_select_arg(std::path::Path::new(r"C:\Program Files\Some App\app.exe")),
            r#"/select,"C:\Program Files\Some App\app.exe""#
        );
        // 无空格路径也一律加引号，行为统一
        assert_eq!(
            explorer_select_arg(std::path::Path::new(r"C:\app\app.exe")),
            r#"/select,"C:\app\app.exe""#
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn normalize_dir_for_explorer_strips_trailing_separator() {
        // 含空格 + 尾部反斜杠：正是 explorer 残缺路径回退「此电脑」的成灾写法
        assert_eq!(
            &*normalize_dir_for_explorer(r"C:\Program Files\Some App\"),
            r"C:\Program Files\Some App"
        );
        // 普通尾部反斜杠
        assert_eq!(&*normalize_dir_for_explorer(r"C:\Tools\"), r"C:\Tools");
        // 正斜杠结尾（手动粘贴）也归一（只剥尾部，内部路径形态不动）
        assert_eq!(&*normalize_dir_for_explorer("C:/Tools/"), "C:/Tools");
        // 无尾部分隔符：原样返回
        assert_eq!(&*normalize_dir_for_explorer(r"C:\Tools"), r"C:\Tools");
        // 盘根「C:\」必须保留：剥成「C:」explorer 会打开该盘当前目录而非根目录
        assert_eq!(&*normalize_dir_for_explorer(r"C:\"), r"C:\");
        // 多个尾部分隔符一起剥
        assert_eq!(&*normalize_dir_for_explorer(r"C:\a\\\\"), r"C:\a");
    }

    #[test]
    fn smb_url_to_unc_converts_share_paths() {
        assert_eq!(
            smb_url_to_unc("smb://nas/media/docs/").as_deref(),
            Some(r"\\nas\media\docs")
        );
        assert_eq!(
            smb_url_to_unc("smb://192.168.1.10/share").as_deref(),
            Some(r"\\192.168.1.10\share")
        );
        // 非 smb 协议 / 只写协议不给主机：不转换（ftp 等交给系统默认处理器）
        assert_eq!(smb_url_to_unc("ftp://example.com/pub"), None);
        assert_eq!(smb_url_to_unc("https://example.com"), None);
        assert_eq!(smb_url_to_unc("smb://"), None);
    }

    #[test]
    fn activate_existing_ignores_non_file_targets() {
        // 目标不是文件（命令行 / URL）时不该去匹配进程，恒 false
        assert!(!activate_existing("not-a-real-file-xyz"));
        assert!(!activate_existing("https://example.com"));
    }

    #[test]
    fn shell_app_target_prefix_gate() {
        // issue #20 实测 AUMID 形态：包系列名!应用 ID，大小写不敏感
        assert!(is_shell_app_target(
            "shell:AppsFolder\\Claude_pzs8sxrjxfjjc!Claude"
        ));
        assert!(is_shell_app_target(
            "shell:appsfolder\\OpenAI.Codex_2p2nqsd0c76g0!App"
        ));
        // 首尾空白容忍（用户手填常见）
        assert!(is_shell_app_target("  shell:AppsFolder\\X!Y  "));
        // 前缀近形一概不收：正斜杠、缺反斜杠、空 AUMID、其它协议
        assert!(!is_shell_app_target("shell:appsfolder/Claude_x!Claude"));
        assert!(!is_shell_app_target("shell:AppsFolderClaude_x!Claude"));
        assert!(!is_shell_app_target("shell:AppsFolder\\"));
        assert!(!is_shell_app_target("shell:AppsFolder\\ "));
        assert!(!is_shell_app_target("shell:printersFolder\\控制面板"));
        assert!(!is_shell_app_target(r"C:\Program Files\App\app.exe"));
        assert!(!is_shell_app_target("https://example.com"));
        assert!(!is_shell_app_target(""));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn split_shell_aumid_extracts_family_and_app() {
        assert_eq!(
            split_shell_aumid("shell:AppsFolder\\Claude_pzs8sxrjxfjjc!Claude"),
            Some(("Claude_pzs8sxrjxfjjc", "Claude"))
        );
        assert_eq!(
            split_shell_aumid("  shell:appsfolder\\OpenAI.Codex_2p2nqsd0c76g0!App "),
            Some(("OpenAI.Codex_2p2nqsd0c76g0", "App"))
        );
        // 无 ! 分隔 / 无前缀 / 仅前缀：None
        assert_eq!(split_shell_aumid("shell:AppsFolder\\NoBang"), None);
        assert_eq!(split_shell_aumid(r"C:\x\app.exe"), None);
        assert_eq!(split_shell_aumid("shell:AppsFolder\\"), None);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn focus_candidate_rejects_hidden_windows() {
        // 2026-09-29 微信 4.1.13「关窗挂托盘」态实测值（同一进程并存的窗口）：
        // 真主窗「微信」——隐藏；外部 SW_SHOW 能拉出来但点击无响应（Qt 认为窗仍隐藏），
        // 必须返回 false 走「重启 exe → 单实例唤起」路径 → 不是候选
        assert!(!is_focus_candidate(false, 2, 0x0000_0100, 941 * 688));
        // 托盘消息辅助窗——隐藏、带标题、面积 1440×753 比真主窗还大，同样不是候选
        assert!(!is_focus_candidate(false, 23, 0x0000_0100, 1440 * 753));
        // Electron（WorkBuddy 5.3）隐藏主窗：外部拉起停留在最后一帧不再重绘 → 不是候选
        assert!(!is_focus_candidate(false, 9, 0x0000_0100, 1532 * 923));

        // 可见/最小化（最小化窗口 WS_VISIBLE 仍置位）照常调度到前台
        assert!(is_focus_candidate(true, 2, 0x0000_0100, 941 * 688));
        // WorkBuddy 最小化实测：可见（iconic）、160×28 的最小化占位矩形
        assert!(is_focus_candidate(true, 9, 0x0000_0100, 160 * 28));

        // 可见但无激活（点击穿透的提示气泡一类）与零面积、无标题窗口照旧排除
        assert!(!is_focus_candidate(true, 5, 0x0800_0100, 10_000));
        assert!(!is_focus_candidate(true, 5, 0x0000_0100, 0));
        assert!(!is_focus_candidate(true, 0, 0x0000_0100, 10_000));
    }
}
