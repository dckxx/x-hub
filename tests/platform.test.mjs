/**
 * 平台差异层（src/utils/platform.ts）单测。
 * 直接以 node:test + 原生类型剥离加载 TS 源码（模块零依赖）：
 *   node --test tests/platform.test.mjs
 *
 * 重点锁「mac 与 Windows 的呈现必须真的不同」：Ctrl 与 ⌘ 在 mac 上是两个键，
 * CommandOrControl 在两端要画成不同样子；应用文件类型 mac 是 .app 目录包、
 * Windows 是 exe/lnk，不能共用一份文案。
 */
import test from 'node:test'
import assert from 'node:assert/strict'
import {
  appFileFilters,
  appFileHint,
  appTargetPlaceholder,
  formatShortcutForDisplay,
  formatShortcutForRecorder,
  isAppPath,
  pathBasename,
  pathSeparator,
  revealLabel,
  splitAccelerator,
  MOD_LABEL,
  IS_MAC,
} from '../src/utils/platform.ts'

// ---- 加速器格式化：mac ----

test('mac：修饰键画成 ⌃⌥⇧⌘ 且紧排在前，主键大写', () => {
  assert.equal(formatShortcutForDisplay('CommandOrControl+Shift+K', true), '⇧⌘K')
  assert.equal(formatShortcutForDisplay('CommandOrControl+K', true), '⌘K')
  // mac 上 Ctrl 与 ⌘ 是两个不同的键，必须区分
  assert.equal(formatShortcutForDisplay('Control+Shift+K', true), '⌃⇧K')
  assert.equal(formatShortcutForDisplay('Alt+K', true), '⌥K')
  assert.equal(formatShortcutForDisplay('Super+K', true), '⌘K')
})

test('mac：主键的本地化写法（空格 / Esc / 反引号 / 方向键 / F 键）', () => {
  assert.equal(formatShortcutForDisplay('CommandOrControl+Shift+Space', true), '⇧⌘空格')
  assert.equal(formatShortcutForDisplay('CommandOrControl+Escape', true), '⌘Esc')
  assert.equal(formatShortcutForDisplay('CommandOrControl+Backquote', true), '⌘`')
  assert.equal(formatShortcutForDisplay('Control+`', true), '⌃`')
  // 方向键与 F 键保持原样
  assert.equal(formatShortcutForDisplay('CommandOrControl+Up', true), '⌘Up')
  assert.equal(formatShortcutForDisplay('Alt+F4', true), '⌥F4')
})

test('mac：小写单字符主键归一为大写（配置里统一好读）', () => {
  assert.equal(formatShortcutForDisplay('CommandOrControl+k', true), '⌘K')
  assert.equal(formatShortcutForDisplay('CommandOrControl+5', true), '⌘5')
})

// ---- 加速器格式化：非 mac ----

test('Windows：CommandOrControl 显示为 Ctrl，其余 token 原样（与旧的 normalizeShortcutDisplay 一致）', () => {
  assert.equal(formatShortcutForDisplay('CommandOrControl+Shift+K', false), 'Ctrl+Shift+K')
  assert.equal(formatShortcutForDisplay('Ctrl+Shift+Space', false), 'Ctrl+Shift+Space')
  // Windows 版本不变：不把 Control 改名、不把 Escape 缩写、不重排
  assert.equal(formatShortcutForDisplay('Control+K', false), 'Control+K')
  assert.equal(formatShortcutForDisplay('Alt+F4', false), 'Alt+F4')
  assert.equal(formatShortcutForDisplay('Ctrl+Shift+Escape', false), 'Ctrl+Shift+Escape')
})

test('Windows：Super / 反引号 / 空格保持原写法（不套 mac 的符号与本地化）', () => {
  assert.equal(formatShortcutForDisplay('Super+A', false), 'Super+A')
  assert.equal(formatShortcutForDisplay('Ctrl+`', false), 'Ctrl+`')
  assert.equal(formatShortcutForDisplay('CommandOrControl+Shift+Space', false), 'Ctrl+Shift+Space')
})

test('两端都不认的写法不丢键：主键原样保留，空串返回空串', () => {
  assert.equal(formatShortcutForDisplay('', true), '')
  assert.equal(formatShortcutForDisplay('CommandOrControl+MediaPlayPause', true), '⌘MediaPlayPause')
})

// ---- 录制器展示 ----

test('录制器逐段拼接、修饰键在前（mac 用 ⌘，其余仍是英文单词）', () => {
  assert.equal(formatShortcutForRecorder('CommandOrControl+Shift+K', true), '⌘ + Shift + K')
  assert.equal(formatShortcutForRecorder('CommandOrControl+K', true), '⌘ + K')
  assert.equal(formatShortcutForRecorder('Alt+Shift+A', true), 'Alt + Shift + A')
  assert.equal(formatShortcutForRecorder('CommandOrControl+Shift+K', false), 'Ctrl + Shift + K')
  assert.equal(formatShortcutForRecorder('Ctrl+K', false), 'Ctrl + K')
})

test('splitAccelerator 去重并按 ⌃⌥⇧⌘ 排序，主键取最后一段', () => {
  assert.deepEqual(splitAccelerator('Shift+CommandOrControl+K'), {
    modifiers: ['shift', 'cmd'],
    main: 'K',
  })
  assert.deepEqual(splitAccelerator('Ctrl+Ctrl+K'), { modifiers: ['ctrl'], main: 'K' })
  assert.deepEqual(splitAccelerator('CommandOrControl+Alt+Shift+K'), {
    modifiers: ['alt', 'shift', 'cmd'],
    main: 'K',
  })
})

// ---- 路径 ----

test('pathBasename 同时认 / 与 \\，兼容尾随分隔符', () => {
  assert.equal(pathBasename('/Users/qe/Documents/a.txt'), 'a.txt')
  assert.equal(pathBasename('C:\\Program Files\\VS Code\\code.exe'), 'code.exe')
  assert.equal(pathBasename('/Applications/Visual Studio Code.app/'), 'Visual Studio Code.app')
  assert.equal(pathBasename('a/b/'), 'b')
  assert.equal(pathBasename(''), '')
  assert.equal(pathBasename('single'), 'single')
})

test('pathSeparator 按平台返回（mac /，Windows \\）', () => {
  assert.equal(pathSeparator(true), '/')
  assert.equal(pathSeparator(false), '\\')
})

// ---- 速达：应用文件类型 ----

test('应用文件过滤器只列 Rust parse_dropped_path 支持的类型：mac 是 .app/.command/.sh，Windows 是 exe/lnk', () => {
  assert.deepEqual(appFileFilters(true), ['app', 'command', 'sh'])
  assert.deepEqual(appFileFilters(false), ['exe', 'lnk'])
})

test('应用文件提示走平台文案，不出现另一端的扩展名', () => {
  const mac = appFileHint(true)
  const win = appFileHint(false)
  assert.match(mac, /\.app/)
  assert.doesNotMatch(mac, /\.exe|\.lnk/)
  // mac 的 Rust parse_dropped_path 认 .command/.sh
  assert.match(mac, /\.command|\.sh\b/)
  assert.match(win, /\.exe/)
  assert.doesNotMatch(win, /\.app\b/)
  // Windows Rust 不支持 .bat/.cmd（拖入会报「仅支持 .exe」）
  assert.doesNotMatch(win, /\.bat|\.cmd/)
})

test('程序路径示例按平台给（mac /Applications，Windows 盘符 + Store shell:）', () => {
  assert.match(appTargetPlaceholder(true), /^如：\/Applications\//)
  assert.doesNotMatch(appTargetPlaceholder(true), /shell:AppsFolder/)
  assert.match(appTargetPlaceholder(false), /^如：C:\\Program Files/)
  assert.match(appTargetPlaceholder(false), /shell:AppsFolder/)
})

test('isAppPath 按平台判定「可启动程序」：mac 认 app/command/sh，Windows 保持 exe/lnk', () => {
  assert.equal(isAppPath('/Applications/Safari.app', true), true)
  assert.equal(isAppPath('/Applications/Safari.app/', true), true)
  assert.equal(isAppPath('/Users/qe/bin/tool.command', true), true)
  assert.equal(isAppPath('/Users/qe/bin/run.sh', true), true)
  assert.equal(isAppPath('C:\\Program Files\\App\\app.exe', true), false)
  assert.equal(isAppPath('C:\\Program Files\\App\\app.exe', false), true)
  assert.equal(isAppPath('C:\\Users\\qe\\Desktop\\chrome.lnk', false), true)
  // Windows Rust 的 match 没有 .bat/.cmd
  assert.equal(isAppPath('C:\\Users\\qe\\Desktop\\run.bat', false), false)
  assert.equal(isAppPath('C:\\Users\\qe\\Desktop\\run.cmd', false), false)
  // Windows 的旧口径只认 exe/lnk：.app 目录不被当作应用（Windows 行为不变）
  assert.equal(isAppPath('/Applications/Safari.app', false), false)
  assert.equal(isAppPath('', false), false)
})

test('revealLabel：mac 是在 Finder 中显示，Windows 是打开文件所在位置', () => {
  assert.equal(revealLabel(true), '在 Finder 中显示')
  assert.equal(revealLabel(false), '打开文件所在位置')
})

// ---- 平台常量 ----

test('MOD_LABEL 与运行平台一致（测试机非 mac 时为 Ctrl）', () => {
  assert.equal(MOD_LABEL, IS_MAC ? '⌘' : 'Ctrl')
})
