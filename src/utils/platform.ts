/**
 * 平台差异层（macOS 适配，纯函数 + 零依赖）。
 *
 * 用途：把「同一个功能在 Windows / macOS 上呈现不同的名字、文件类型、键位写法」集中到一处，
 * 组件只消费这里导出的常量/函数，不在模板里写两份硬编码文案（双份文案必然漂移）。
 *
 * 两条工程约束：
 * 1. **不 import 任何模块**——tests/platform.test.mjs 用 `node --test` 直接加载本文件
 *    （Node 原生类型剥离能吞掉类型，但 ESM 要求相对 import 带 `.ts` 扩展名；本文件保持叶子模块
 *    后，任何测试/入口都能零配置加载它）。
 * 2. **纯逻辑带参数**——所有判断平台的函数都接收 `mac = IS_MAC` 参数，这样单测能在
 *    Windows / macOS 两种形态上分别断言，不需要伪造 `navigator`。
 *
 * 模块加载时会给 `<html>` 打 `data-platform="mac|win|linux"`（见文件末尾），供 style.css
 * 里少量确需按平台分叉的规则（字体平滑、滚动条）选择，不能靠 CSS 自己嗅探系统。
 */

// ---- 平台识别（SSR / node 单测环境安全：没有 navigator 时一律按非 mac 处理） ----

/** 是否 macOS（含 iPadOS 的桌面形态 Safari）。判定口径与 Tauri 侧 `cfg!(target_os = "macos")` 对齐 */
export const IS_MAC: boolean =
  typeof navigator !== 'undefined' &&
  (/Mac|iPhone|iPad|iPod/.test(navigator.userAgent ?? '') ||
    /Mac|iPhone|iPad|iPod/.test(navigator.platform ?? ''))

/**
 * 是否 Windows。必须先排除 mac：WebView2 的 UA 在 mac 上不会出现 Windows，
 * 但个别桌面壳会拼 UA，先判 mac 更稳。
 */
export const IS_WINDOWS: boolean =
  !IS_MAC && typeof navigator !== 'undefined' && /Windows|Win32|Win64/.test(navigator.userAgent ?? '')

/** 是否 Linux（按 UA 判定；node 测试环境三者皆 false，走「其它」分支） */
export const IS_LINUX: boolean =
  !IS_MAC && !IS_WINDOWS && typeof navigator !== 'undefined' && /Linux|X11/.test(navigator.userAgent ?? '')

/**
 * 主修饰键的展示符号：mac 是 ⌘（Command），Windows 是 Ctrl。
 * 只用于「一句文案里要提到主修饰键」的场合（如「已复制，按 ⌘V 粘贴」），
 * 完整键位请走 formatShortcutForDisplay。
 */
export const MOD_LABEL: string = IS_MAC ? '⌘' : 'Ctrl'

// ---- 快捷键加速器 → 展示串 ----

/** 规范化后的修饰键分类（与 tauri-plugin-global-shortcut 的解析词对齐，但按语义归类） */
type ModifierKind = 'ctrl' | 'alt' | 'shift' | 'cmd' | 'win'

/**
 * 加速器里的修饰键写法 → 语义类别。
 * 「CommandOrControl」是跨平台写法：它在 mac 上是 ⌘、在 Windows 上是 Ctrl，
 * 所以**不能**在归一阶段就画成某一种符号，只能记成 'cmd' 到渲染时再按平台决定。
 */
const MODIFIER_ALIASES: Record<string, ModifierKind> = {
  commandorcontrol: 'cmd',
  commandorctrl: 'cmd',
  cmdorctrl: 'cmd',
  cmdorcontrol: 'cmd',
  command: 'cmd',
  cmd: 'cmd',
  meta: 'cmd',
  // Super/Win 在 mac 上就是 Command 键（渲染成 ⌘），在 Windows 上才是 Win 键
  super: 'win',
  win: 'win',
  windows: 'win',
  control: 'ctrl',
  ctrl: 'ctrl',
  alt: 'alt',
  option: 'alt',
  opt: 'alt',
  shift: 'shift',
}

function modifierOf(token: string): ModifierKind | null {
  const key = token.trim().toLowerCase()
  // 用 hasOwnProperty：`constructor` / `__proto__` 这类 token 不能命中原型链
  return Object.prototype.hasOwnProperty.call(MODIFIER_ALIASES, key) ? MODIFIER_ALIASES[key] : null
}

/**
 * mac 上的符号映射：⌃ Control / ⌥ Option / ⇧ Shift / ⌘ Command。
 * **Ctrl 与 ⌘ 在 mac 上是两个不同的键**（Ctrl+K 是「移到行尾」一类的 emacs 键位，
 * ⌘K 才是应用快捷键），所以两者必须画成不同符号，绝不能像 Windows 那样都写成 Ctrl。
 */
const MAC_MOD_LABEL: Record<ModifierKind, string> = {
  ctrl: '⌃',
  alt: '⌥',
  shift: '⇧',
  cmd: '⌘',
  win: '⌘', // 配置里若写了 Super/Win，在 mac 上语义就是 Command 键
}

/** 非 mac 的写法：CommandOrControl/Command 一律显示成 Ctrl，Super 才是 Win 键 */
const OTHER_MOD_LABEL: Record<ModifierKind, string> = {
  ctrl: 'Ctrl',
  alt: 'Alt',
  shift: 'Shift',
  cmd: 'Ctrl',
  win: 'Win',
}

/**
 * 录制器里的修饰键写法：mac 只把 Command 画成 ⌘，其余保持英文单词。
 * 理由——录制中是「边按边看」，⌘ 是用户认得的键帽符号，而 ⇧/⌥ 混在英文主键里
 * 反而不好读；形如 `⌘ + Shift + K` 与系统「键盘快捷键」面板的写法一致。
 */
const RECORDER_MAC_LABEL: Record<ModifierKind, string> = {
  ctrl: 'Ctrl',
  alt: 'Alt',
  shift: 'Shift',
  cmd: '⌘',
  win: '⌘',
}

/** 主键的展示名：`Escape`→Esc、`Backquote`→` 等；单字符主键统一大写 */
const MAIN_KEY_LABELS: Record<string, string> = {
  Escape: 'Esc',
  Esc: 'Esc',
  Backquote: '`',
  Backslash: '\\',
  Semicolon: ';',
  Quote: "'",
  Comma: ',',
  Period: '.',
  Slash: '/',
  Minus: '-',
  Equal: '=',
  BracketLeft: '[',
  BracketRight: ']',
  // 方向键与 F 键保持原样：`Up`/`F5` 这类写法在两端设置界面里都是通用词，
  // 换成本地化箭头（↑/←）会与「这是哪个物理键」的表述产生歧义，故不做映射。
}

/** 修饰键固定顺序：⌃⌥⇧⌘（mac 系统「键盘快捷键」面板的同一顺序） */
const MAC_MODIFIER_ORDER: ModifierKind[] = ['ctrl', 'alt', 'shift', 'cmd', 'win']
/** 非 mac 的展示顺序：Ctrl（含 CommandOrControl）在最前，与 Windows 用户「Ctrl+Shift+X」的写法一致 */
const OTHER_MODIFIER_ORDER: ModifierKind[] = ['cmd', 'ctrl', 'alt', 'shift', 'win']

/** 加速器拆成「修饰键集合 + 主键」（修饰键去重并排好，主键取最后一个非修饰键） */
export function splitAccelerator(accel: string): { modifiers: ModifierKind[]; main: string } {
  const found = new Set<ModifierKind>()
  let main = ''
  // `+` 自己当主键时写作结尾的 `++`（`Ctrl++` / `CommandOrControl+Shift++`）：先摘出来，
  // 否则 split('+') 会得到空 token 把主键弄丢（mac 显示成只剩 ⌃，没有主键）。
  let rest = accel.trim()
  if (rest.endsWith('++')) {
    main = '+'
    rest = rest.slice(0, -2)
  }
  for (const raw of rest.split('+')) {
    const token = raw.trim()
    if (!token) continue
    const mod = modifierOf(token)
    if (mod) {
      found.add(mod)
      continue
    }
    // 配置里只会有一个主键，异常输入（多段）取最后一段，与 tauri 插件「修饰键在前、主键在最后」一致
    main = token
  }
  return { modifiers: MAC_MODIFIER_ORDER.filter((m) => found.has(m)), main }
}

/** mac 上 cmd 与 win 都画成 ⌘：同时写了 CommandOrControl+Super 时只画一个 ⌘ */
function dedupeMacCommand(modifiers: ModifierKind[]): ModifierKind[] {
  return modifiers.includes('cmd') ? modifiers.filter((m) => m !== 'win') : modifiers
}

/** 按平台习惯重排修饰键（mac 符号串 ⇧⌘ / Windows 用 + 连接，主修饰键位置不同） */
function orderModifiers(modifiers: ModifierKind[], mac: boolean): ModifierKind[] {
  const order = mac ? MAC_MODIFIER_ORDER : OTHER_MODIFIER_ORDER
  return order.filter((m) => modifiers.includes(m))
}

/**
 * 主键展示名：单字符大写，具名键走映射表，F 键归一为大写。
 * `Space` 只有 mac 写成「空格」（mac 键盘上这颗键的官方称呼），Windows 仍写 Space
 * （Windows 用户与各软件的快捷键提示里都是 `Ctrl+Shift+Space` 这种写法）。
 */
export function formatMainKey(key: string, mac: boolean = IS_MAC): string {
  const k = key.trim()
  if (!k) return ''
  if (k.length === 1) return k.toUpperCase()
  if (/^(space|spacebar)$/i.test(k)) return mac ? '空格' : 'Space'
  // 同样走 hasOwnProperty：`constructor` 这种主键名不能命中原型链拿回一个函数
  const cap = k[0].toUpperCase() + k.slice(1)
  const own = (key: string) => Object.prototype.hasOwnProperty.call(MAIN_KEY_LABELS, key)
  const mapped = own(k) ? MAIN_KEY_LABELS[k] : own(cap) ? MAIN_KEY_LABELS[cap] : undefined
  if (mapped) return mapped
  if (/^F\d{1,2}$/i.test(k)) return k.toUpperCase()
  return k
}

/**
 * 加速器 → 平台习惯的展示串。
 *
 * - mac：`CommandOrControl+Shift+K` → `⇧⌘K`（符号紧排、修饰键在前，顺序 ⌃⌥⇧⌘）
 * - 其它：`CommandOrControl+Shift+K` → `Ctrl+Shift+K`（用 `+` 连接）
 *
 * 传入 `mac` 参数以便单测在两种形态间切换（默认取当前运行平台）。
 */
export function formatShortcutForDisplay(accel: string, mac: boolean = IS_MAC): string {
  if (!mac) {
    // Windows（及其它非 mac）展示口径与旧 normalizeShortcutDisplay 逐字一致：只把跨平台的
    // CommandOrControl 换成 Ctrl，其余 token 原样（不重排 / 不改名 Escape→Esc / 不改大小写）。
    // 统一化的「好处」只给 macOS，Windows 用户看到的文本不能变。
    return accel
      .split('+')
      .map((p) => (p.trim() === 'CommandOrControl' ? 'Ctrl' : p))
      .join('+')
  }
  const { modifiers: rawModifiers, main } = splitAccelerator(accel)
  const labels = orderModifiers(dedupeMacCommand(rawModifiers), true).map((m) => MAC_MOD_LABEL[m])
  const mainLabel = formatMainKey(main, true)
  return `${labels.join('')}${mainLabel}`
}

/** 录制器里的修饰键排序：主修饰键（⌘/Ctrl）最前，其余按 ⌥⇧ 顺序 */
const RECORDER_RANK: Record<ModifierKind, number> = { cmd: 0, ctrl: 1, alt: 2, shift: 3, win: 4 }

/**
 * 加速器 → 录制器里的展示串（逐段用 ` + ` 拼接、修饰键在前）：
 * `CommandOrControl+Shift+K` → mac `⌘ + Shift + K` / 其它 `Ctrl + Shift + K`。
 *
 * 录制器用它而不是 formatShortcutForDisplay：录制过程中键还在一个个按下来，
 * 符号紧排（`⇧⌘`）会让人看不出当前已经攒了哪几个键。
 */
export function formatShortcutForRecorder(accel: string, mac: boolean = IS_MAC): string {
  // 录制器的修饰键顺序把主修饰键（⌘）放最前：`⌘ + Shift + K` 读起来最像「一个快捷键」，
  // 而符号展示串（formatShortcutForDisplay）按 mac 系统习惯把 ⌘ 放最后（⇧⌘K）。
  const { modifiers, main } = splitAccelerator(accel)
  const ordered = [...(mac ? dedupeMacCommand(modifiers) : modifiers)].sort((a, b) => RECORDER_RANK[a] - RECORDER_RANK[b])
  const labels = ordered.map((m) => (mac ? RECORDER_MAC_LABEL[m] : OTHER_MOD_LABEL[m]))
  return [...labels, formatMainKey(main, mac)].filter(Boolean).join(' + ')
}

// ---- 路径 ----

/** 路径分隔符：mac 是 `/`，Windows 是 `\`（只用于拼给人看的路径示例，不要拿它拼真实路径） */
export function pathSeparator(mac: boolean = IS_MAC): string {
  return mac ? '/' : '\\'
}

/**
 * 取路径最后一段（文件名/目录名）。
 * 同时认 `/` 与 `\`——应用里到处是「后端可能回 Windows 路径、用户又可能在 mac 上选路径」的混合数据，
 * 按当前平台只认一种分隔符会在另一侧得到整条路径。
 */
export function pathBasename(p: string): string {
  const trimmed = p.replace(/[\\/]+$/, '')
  if (!trimmed) return ''
  return trimmed.slice(Math.max(trimmed.lastIndexOf('/'), trimmed.lastIndexOf('\\')) + 1)
}

// ---- 速达：应用 / 文件类型 ----

/**
 * 「选择应用」文件对话框的扩展名白名单。
 * - mac：`.app` 是**目录包**（Finder 里当单个应用显示），Rust `parse_dropped_path_macos`
 *   还认 `.command`/`.sh` 与带执行位的文件；对话框里列最常见的前三类。
 * - 其它：exe/lnk（Windows 的程序与快捷方式）。
 */
export function appFileFilters(mac: boolean = IS_MAC): string[] {
  return mac ? ['app', 'command', 'sh'] : ['exe', 'lnk']
}

/** 「可选什么程序」的一句话说明；两边文件类型完全不同，不能共用一个 .exe 文案 */
export function appFileHint(mac: boolean = IS_MAC): string {
  return mac
    ? '选择 .app 应用（也可选 .command / .sh 脚本）；.app 在 Finder 里是应用包，不是单个文件'
    : '选择 .exe 程序或 .lnk 快捷方式'
}

export const APP_FILE_HINT: string = appFileHint()

/** 「程序路径」输入框的示例；mac 给 /Applications 下的应用包，Windows 给 exe 与 Store 应用的 shell: 写法 */
export function appTargetPlaceholder(mac: boolean = IS_MAC): string {
  return mac
    ? '如：/Applications/Visual Studio Code.app'
    : '如：C:\\Program Files\\...\\code.exe；Store 应用填 shell:AppsFolder\\包名!应用ID'
}

/**
 * 这个路径是否应该按「可启动程序」处理（决定拖入后走 parse_dropped_path 解析名称/图标，
 * 还是走 inspect_path 当普通文件导入）。
 * mac 上 .app 是目录包，不能靠「是不是文件」判断，只能认扩展名（Rust 的 mac 分支还认
 * `.command`/`.sh` 与带执行位的文件；这里按扩展名判定，最后由后端 parse_dropped_path 把关）。
 * Windows 分支保持旧口径：只认 exe / lnk（不把 .app 目录当应用，Windows 行为不变）。
 */
export function isAppPath(p: string, mac: boolean = IS_MAC): boolean {
  if (!p) return false
  // 用 basename 解掉尾随分隔符：`/Applications/Foo.app/` 也要认
  const name = pathBasename(p)
  return mac ? /\.(app|command|sh)$/i.test(name) : /\.(exe|lnk)$/i.test(name)
}

// ---- 资源管理器 / Finder ----

/**
 * 「打开资源所在位置」的按钮/菜单文案。
 * mac 没有「资源管理器」，对应的是 Finder 的「在 Finder 中显示」（Reveal in Finder）；
 * Windows 资源管理器的原话是「打开文件所在位置」。
 */
export function revealLabel(mac: boolean = IS_MAC): string {
  return mac ? '在 Finder 中显示' : '打开文件所在位置'
}

// ---- 页面级平台标记（供 style.css 的平台差异规则选择） ----
// CSS 没有可靠的平台媒体查询，字体平滑/滚动条这类只能在样式层分叉的少数规则靠这个属性选。
// 模块被任意组件 import 时就会打上标记；node 单测环境没有 document，直接跳过。
if (typeof document !== 'undefined' && document.documentElement) {
  document.documentElement.dataset.platform = IS_MAC ? 'mac' : IS_WINDOWS ? 'win' : 'linux'
}
