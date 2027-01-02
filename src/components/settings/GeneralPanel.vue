<script setup lang="ts">
// 常规大类（常规 / 悬浮球 / 快捷键）
//
// 从 SettingsView.vue 拆出（见该文件顶部说明）：设置页按大类按需加载，
// 首次打开只需外壳 + 当前大类的代码，切大类时才加载对应面板。
import { computed, inject, onBeforeUnmount, onMounted, ref } from 'vue';
import { Keyboard, RotateCcw } from '@lucide/vue';
import { isTauri, tauriApi } from '../../api/tauri';
import type { AutostartStatus, ExtensionShortcutGroup, ExtensionShortcutInfo } from '../../api/tauri';
import { useStore } from '../../stores/workbench';
import { useShortcutRecorder } from '../../composables/useShortcutRecorder';
import { parseXHubError } from '../../composables/useExtensionFrame';
import { FLOATING_BALL_BUTTONS, FLOATING_BALL_MAX_BUTTONS } from '../../composables/floatingBallButtons';
import { formatShortcutForDisplay, IS_MAC } from '../../utils/platform';
import AppLockSettings from './AppLockSettings.vue';

const showToast = inject<(msg: string) => void>('showToast', () => {})
const store = useStore()

// ---- 平台差异文案（macOS 适配）：自启动相关的叫法/说明按平台分叉 ----
// 「开机自启动」在 mac 上是登录时由 LaunchAgent 拉起，界面该叫「登录时启动」；
// 托盘在 mac 上叫「菜单栏」（状态项）。只改确属平台差异的措辞，其余保持原文。
// 提示语里的简称：Windows 沿用既有「开机自启动」措辞（逐字不变），mac 用「登录时启动」
const autostartWord = IS_MAC ? '登录时启动' : '开机自启动';
const autostartDesc = IS_MAC
  ? '通过 LaunchAgent 在登录时静默启动并驻留菜单栏（不弹出主窗口，点菜单栏图标可随时唤出）'
  : '登录 Windows 后自动在后台运行并驻留托盘（不弹出主窗口，点托盘图标可随时唤出）';

// 快捷键默认值（规范串；value 存规范串，展示由 recorder 的 display 统一计算）。
// 与 Rust shortcut.rs 的默认值同口径：mac 走 ⌘ 系、Windows 走 Ctrl 系。
const SC_GLOBAL = IS_MAC ? 'CommandOrControl+Shift+Space' : 'Ctrl+Shift+Space';
const SC_CLIPBOARD = IS_MAC ? 'CommandOrControl+Alt+V' : 'Ctrl+`';
const SC_SEARCH = IS_MAC ? 'CommandOrControl+K' : 'Ctrl+K';
const SC_CHAT = IS_MAC ? 'CommandOrControl+Shift+K' : 'Ctrl+Shift+K';
const SC_NOTES = IS_MAC ? 'CommandOrControl+Shift+N' : 'Ctrl+Shift+N';
const SC_SHOT = IS_MAC ? 'CommandOrControl+Shift+A' : 'Ctrl+Shift+A';

// 快捷键输入框的占位示例按平台生成（mac ⇧⌘K / ⌥⌘V 一类写法 / Windows Ctrl+Shift+K），不写两份硬编码
const PH_GLOBAL = formatShortcutForDisplay(SC_GLOBAL);
const PH_CLIPBOARD = formatShortcutForDisplay(SC_CLIPBOARD);
const PH_SEARCH = formatShortcutForDisplay(SC_SEARCH);
const PH_CHAT = formatShortcutForDisplay(SC_CHAT);
const PH_NOTES = formatShortcutForDisplay(SC_NOTES);
const PH_SHOT = formatShortcutForDisplay(SC_SHOT);

// ---- macOS 隐私权限（辅助功能 / 屏幕录制）：只查询 + 跳转系统设置 ----
const macPerms = ref<{ accessibility: boolean; screen_recording: boolean } | null>(null)
const macPermsFailed = ref(false)
let macPermsSeq = 0

async function refreshMacPerms() {
  if (!IS_MAC || !isTauri()) return
  const seq = ++macPermsSeq
  try {
    const result = await tauriApi.macosPermissionStatus()
    if (seq !== macPermsSeq) return // 只采纳最后一次「刷新状态」的结果，先发后到不覆盖
    macPermsFailed.value = false
    macPerms.value = result
  } catch {
    // 查询失败（老版本/非 Tauri）不打扰用户：显示「查询失败」，按钮仍可跳转
    if (seq === macPermsSeq) macPermsFailed.value = true
  }
}

function openPrivacyPane(pane: 'Privacy_Accessibility' | 'Privacy_ScreenCapture') {
  void tauriApi.macosOpenPrivacyPane(pane).catch((e) => showToast(String(e)))
}

// ---- 桌面悬浮球（ADR 0004）：启用 / 贴边自动隐藏 / 与主窗同显 / 静止转动 / 环形按钮增删排序 ----
const ballButtons = computed(() => store.state.config.floating_ball_buttons ?? [])

function onToggleFloatingBall() {
  void store.setFloatingBallEnabled(!store.state.config.floating_ball_enabled)
}

function onToggleFloatingBallAutoHide() {
  void store.setFloatingBallAutoHide(!store.state.config.floating_ball_auto_hide)
}

function onToggleFloatingBallWithMain() {
  void store.setFloatingBallWithMain(!store.state.config.floating_ball_with_main)
}

function onToggleFloatingBallIdleSpin() {
  void store.setFloatingBallIdleSpin(!store.state.config.floating_ball_idle_spin)
}

async function addBallButton(id: string) {
  if (ballButtons.value.includes(id) || ballButtons.value.length >= FLOATING_BALL_MAX_BUTTONS) return
  await store.setFloatingBallButtons([...ballButtons.value, id])
}

async function removeBallButton(id: string) {
  await store.setFloatingBallButtons(ballButtons.value.filter((b) => b !== id))
}

async function moveBallButton(index: number, delta: number) {
  const target = index + delta
  if (target < 0 || target >= ballButtons.value.length) return
  const arr = [...ballButtons.value]
  ;[arr[index], arr[target]] = [arr[target], arr[index]]
  await store.setFloatingBallButtons(arr)
}

// ---- 快捷键录入：4 个可自定义快捷键（主窗/剪贴板/搜索/AI 对话）共用一套录制逻辑
//（见 composables/useShortcutRecorder.ts） ----
const {
  value: shortcut,
  display: shortcutDisplay,
  onInput: onShortcutInput,
  onFocus: onShortcutFocus,
  error: shortcutError,
  listening: shortcutListening,
  inputRef: shortcutInputRef,
  commit: commitShortcut,
  startListening: startListeningShortcut,
  onBlur: onShortcutBlur,
  onKeydown: onShortcutKeydown,
} = useShortcutRecorder({
  initial: store.state.config.global_shortcut || SC_GLOBAL,
  label: '全局快捷键',
  save: (v) => store.setGlobalShortcut(v),
  showToast,
})

const {
  value: clipShortcut,
  display: clipShortcutDisplay,
  onInput: onClipShortcutInput,
  onFocus: onClipShortcutFocus,
  saved: clipSavedShortcut,
  error: clipError,
  listening: clipListening,
  inputRef: clipInputRef,
  commit: commitClipShortcut,
  startListening: startListenClipShortcut,
  onBlur: onClipShortcutBlur,
  onKeydown: onClipShortcutKeydown,
} = useShortcutRecorder({
  initial: store.state.config.clipboard_shortcut || SC_CLIPBOARD,
  label: '剪贴板快捷键',
  save: (v) => store.setClipboardShortcut(v),
  showToast,
})

const {
  value: searchShortcut,
  display: searchShortcutDisplay,
  onInput: onSearchShortcutInput,
  onFocus: onSearchShortcutFocus,
  error: searchError,
  listening: searchListening,
  inputRef: searchInputRef,
  commit: commitSearchShortcut,
  startListening: startListenSearchShortcut,
  onBlur: onSearchShortcutBlur,
  onKeydown: onSearchShortcutKeydown,
} = useShortcutRecorder({
  initial: store.state.config.search_shortcut || SC_SEARCH,
  label: '搜索快捷键',
  save: (v) => store.setSearchShortcut(v),
  showToast,
})

const {
  value: chatShortcut,
  display: chatShortcutDisplay,
  onInput: onChatShortcutInput,
  onFocus: onChatShortcutFocus,
  error: chatError,
  listening: chatListening,
  inputRef: chatInputRef,
  commit: commitChatShortcut,
  startListening: startListenChatShortcut,
  onBlur: onChatShortcutBlur,
  onKeydown: onChatShortcutKeydown,
} = useShortcutRecorder({
  initial: store.state.config.chat_shortcut || SC_CHAT,
  label: 'AI 对话快捷键',
  save: (v) => store.setChatShortcut(v),
  showToast,
})

const {
  value: notesShortcut,
  display: notesShortcutDisplay,
  onInput: onNotesShortcutInput,
  onFocus: onNotesShortcutFocus,
  error: notesError,
  listening: notesListening,
  inputRef: notesInputRef,
  commit: commitNotesShortcut,
  startListening: startListenNotesShortcut,
  onBlur: onNotesShortcutBlur,
  onKeydown: onNotesShortcutKeydown,
} = useShortcutRecorder({
  initial: store.state.config.notes_shortcut || SC_NOTES,
  label: '速记快捷键',
  save: (v) => store.setNotesShortcut(v),
  showToast,
})

const {
  value: shotShortcut,
  display: shotShortcutDisplay,
  onInput: onShotShortcutInput,
  onFocus: onShotShortcutFocus,
  error: shotError,
  listening: shotListening,
  inputRef: shotInputRef,
  commit: commitShotShortcut,
  startListening: startListenShotShortcut,
  onBlur: onShotShortcutBlur,
  onKeydown: onShotShortcutKeydown,
} = useShortcutRecorder({
  initial: store.state.config.shot_shortcut || SC_SHOT,
  label: '截图快捷键',
  save: (v) => store.setShotShortcut(v),
  showToast,
})

// inputRef 仅在模板 ref 绑定中使用（把 DOM 输入框连到 recorder 内部，点击「录入」自动聚焦），
// vue-tsc 不把模板 ref 视为「读取」，这里显式求值一次以通过 noUnusedLocals
void shortcutInputRef
void clipInputRef
void searchInputRef
void chatInputRef
void notesInputRef
void shotInputRef

// ---- 扩展快捷键（docs/extension-shortcut-plan.md）：扩展在 manifest 声明的全局快捷键在此统一管理 ----
// 数据是 Rust plan() 裁定后的（state / reason / effective_key），改键 / 开关 / 恢复默认都经 Rust
// 重新裁定并同步注册，冲突时后端 reject 且不保存（与宿主六个键同一套红字口径）。
// 录制复用 useShortcutRecorder：**一个实例服务所有行**——录制中那行渲染 recorder 的 input，
// 其余行渲染静态键位（composable 必须在 setup 顶层调用，不能在 v-for 里按行动态创建）
const extShortcutGroups = ref<ExtensionShortcutGroup[]>([])
const extRecording = ref<{ extId: string; actionId: string } | null>(null)
const extShortcutBusy = ref(false)

const {
  value: extRecValue,
  saved: extRecSaved,
  display: extRecDisplay,
  error: extRecError,
  listening: extRecListening,
  inputRef: extRecInputRef,
  startListening: startExtRecListening,
  onBlur: onExtRecBlur,
  onKeydown: onExtRecKeydown,
} = useShortcutRecorder({
  initial: '',
  label: '扩展快捷键',
  // 返回后端归一后的最终值；CONFLICT / INVALID_ARGUMENT 前缀剥掉，recorder 的 error 只放人话
  save: async (v) => {
    const target = extRecording.value
    if (!target) return v
    try {
      const info = await tauriApi.setExtensionShortcutKey(target.extId, target.actionId, v)
      await refreshExtShortcuts()
      return info.effective_key
    } catch (e) {
      throw parseXHubError(e).message
    }
  },
  showToast,
})
void extRecSaved // recorder 内部比对用，模板不读

/**
 * 录制中那行 input 的函数 ref。**v-for 里不能用字符串 ref**：Vue 3 会把它收集成数组，
 * recorder 的 `inputRef.value?.focus()` 报 `focus is not a function`、输入框拿不到焦点、
 * 按键全丢（2027-01-01 真机日志踩过）。函数 ref 每次渲染直接给元素，卸载时给 null
 */
function setExtRecInput(el: unknown) {
  extRecInputRef.value = (el as HTMLInputElement | null) ?? null
}

async function refreshExtShortcuts() {
  if (!isTauri()) return
  try {
    extShortcutGroups.value = await tauriApi.listExtensionShortcuts()
  } catch {
    /* 老后端没有该命令：分组不渲染 */
  }
}

function isRecording(extId: string, actionId: string): boolean {
  return extRecListening.value && extRecording.value?.extId === extId && extRecording.value.actionId === actionId
}

function startRecordExt(g: ExtensionShortcutGroup, s: ExtensionShortcutInfo) {
  extRecording.value = { extId: g.ext_id, actionId: s.action_id }
  // recorder 以 value/saved 为「原值」：取消录制要还原到当前生效键，提交相同值时不重复保存
  extRecValue.value = s.effective_key
  extRecSaved.value = s.effective_key
  startExtRecListening()
}

async function toggleExtShortcut(g: ExtensionShortcutGroup, s: ExtensionShortcutInfo) {
  if (extShortcutBusy.value) return
  extShortcutBusy.value = true
  // state === 'disabled' 才是「当前已禁用」；启用 = 取反
  const next = s.state === 'disabled'
  try {
    await tauriApi.setExtensionShortcutEnabled(g.ext_id, s.action_id, next)
    showToast(next ? `「${s.title}」快捷键已启用` : `「${s.title}」快捷键已禁用（键值保留，随时可重开）`)
    await refreshExtShortcuts()
  } catch (e) {
    showToast(`设置失败：${parseXHubError(e).message}`)
  } finally {
    extShortcutBusy.value = false
  }
}

async function resetExtShortcut(g: ExtensionShortcutGroup, s: ExtensionShortcutInfo) {
  try {
    await tauriApi.setExtensionShortcutKey(g.ext_id, s.action_id, null)
    showToast(`「${s.title}」已恢复默认快捷键`)
    await refreshExtShortcuts()
  } catch (e) {
    showToast(`恢复失败：${parseXHubError(e).message}`)
  }
}

let unlistenExtShortcuts: (() => void) | null = null
let extShortcutsUnmounted = false

// ---- 快捷键启用/禁用：关掉 = 注销热键但保留键值（重开即恢复），比「清空」更明确、不会误失效 ----
type ShortcutKind = 'main' | 'clipboard' | 'search' | 'chat' | 'notes' | 'shot'

function shortcutEnabled(kind: ShortcutKind): boolean {
  const c = store.state.config
  switch (kind) {
    case 'main':
      return c.global_shortcut_enabled
    case 'clipboard':
      return c.clipboard_shortcut_enabled
    case 'search':
      return c.search_shortcut_enabled
    case 'chat':
      return c.chat_shortcut_enabled
    case 'notes':
      return c.notes_shortcut_enabled
    case 'shot':
      return c.shot_shortcut_enabled
  }
}

const shortcutToggleBusy = ref(false)

async function toggleShortcutEnabled(kind: ShortcutKind) {
  if (shortcutToggleBusy.value) return
  const next = !shortcutEnabled(kind)
  shortcutToggleBusy.value = true
  try {
    await store.setShortcutEnabled(kind, next)
    const label = { main: '全局', clipboard: '剪贴板', search: '搜索', chat: 'AI 对话', notes: '速记', shot: '截图' }[kind]
    showToast(next ? `${label}快捷键已启用` : `${label}快捷键已禁用（键值保留，随时可重开）`)
  } catch (e) {
    showToast(`设置失败：${String(e)}`)
  } finally {
    shortcutToggleBusy.value = false
  }
}

// ---- 右下角通知驻留时长（秒；后端每条通知都带当前值下发，改完立即生效） ----
const noticeSeconds = ref(5)
const noticeSaving = ref(false)

function commitNoticeDuration() {
  const sec = Math.min(60, Math.max(1, Math.round(Number(noticeSeconds.value) || 0)))
  noticeSeconds.value = sec
  if (!isTauri() || noticeSaving.value) return
  const ms = sec * 1000
  if (ms === (store.state.config.notice_duration_ms ?? 5000)) return
  noticeSaving.value = true
  void store
    .setNoticeDuration(ms)
    .then(() => showToast(`通知驻留时长已设为 ${sec} 秒`))
    .catch((e) => showToast(`设置失败：${String(e)}`))
    .finally(() => {
      noticeSaving.value = false
    })
}

// ---- 开机自启动（Windows 注册表 / macOS LaunchAgent：文案与状态探测两平台共用） ----
const autostartBusy = ref(false)
// 系统真实状态探测：区分「用户开了开关」与「登录时是否真的会拉起」
const autostartStatus = ref<AutostartStatus | null>(null)
// 意图为开、但实际不会生效 → 判定失效，提示修复
const autostartFailed = computed(
  () => !!autostartStatus.value && autostartStatus.value.configured && !autostartStatus.value.enabled,
)
const autostartFailReason = computed(() => {
  const s = autostartStatus.value
  if (!s) return ''
  if (s.os_disabled)
    return IS_MAC ? '已被系统设置或安全软件从登录项中移除' : '已被系统或安全软件在「启动项」中禁用'
  if (!s.registered) return '注册信息丢失或程序路径已变更'
  return IS_MAC ? '当前不会在登录时启动' : '当前不会开机自启'
})

async function refreshAutostartStatus() {
  if (!isTauri()) return
  try {
    autostartStatus.value = await tauriApi.getRunAtStartup()
  } catch {
    // 探测失败不影响开关本身，保持上次值
  }
}

// 一键修复：重新按当前 exe 写入 Run 键并清掉系统的「禁用启动项」标记
async function repairAutostart() {
  if (autostartBusy.value) return
  autostartBusy.value = true
  try {
    await store.setRunAtStartup(true)
    await refreshAutostartStatus()
    showToast(
      autostartFailed.value
        ? IS_MAC
          ? '修复未完全生效，请检查「系统设置 → 通用 → 登录项」'
          : '修复未完全生效，请检查安全软件启动项设置'
        : `${autostartWord}已修复`,
    )
  } catch (e) {
    showToast(`修复失败：${String(e)}`)
  } finally {
    autostartBusy.value = false
  }
}

async function onToggleAutostart() {
  if (autostartBusy.value) return
  autostartBusy.value = true
  const next = !store.state.config.run_at_startup
  try {
    await store.setRunAtStartup(next)
    await refreshAutostartStatus()
    showToast(next ? `已开启${autostartWord}` : `已关闭${autostartWord}`)
  } catch (e) {
    showToast(`设置失败：${String(e)}`)
  } finally {
    autostartBusy.value = false
  }
}

onMounted(async () => {

  if (!isTauri()) return

  // macOS 隐私权限状态（非 macOS 内部直接跳过）
  void refreshMacPerms()

  // value 现在是规范串（原样存/取），展示交给 recorder 的 display 计算
  shortcut.value = await tauriApi.getGlobalShortcut()

  void refreshAutostartStatus()

  clipShortcut.value = store.state.config.clipboard_shortcut || SC_CLIPBOARD

  clipSavedShortcut.value = clipShortcut.value

  searchShortcut.value = store.state.config.search_shortcut || SC_SEARCH

  chatShortcut.value = store.state.config.chat_shortcut || SC_CHAT

  notesShortcut.value = store.state.config.notes_shortcut || SC_NOTES

  shotShortcut.value = store.state.config.shot_shortcut || SC_SHOT

  noticeSeconds.value = Math.round((store.state.config.notice_duration_ms ?? 5000) / 1000)

  // 扩展快捷键：加载裁定结果 + 监听 Rust 广播（用户 / 扩展改键、权限开关、装卸扩展）
  void refreshExtShortcuts()
  void import('@tauri-apps/api/event')
    .then(({ listen }) => listen('extension-shortcuts-changed', () => void refreshExtShortcuts()))
    .then((un) => {
      if (extShortcutsUnmounted) un()
      else unlistenExtShortcuts = un
    })
    .catch(() => {})

})
onBeforeUnmount(() => {
  extShortcutsUnmounted = true
  unlistenExtShortcuts?.()
  unlistenExtShortcuts = null
})
</script>

<template>
        <section id="sv-sec-general" class="sv-sec" aria-label="常规">
          <h3 class="sv-sec-title">常规</h3>
          <div class="setting-row">
            <div class="setting-info">
              <!-- 两个静态标题而不是一个插值：settingsIndex.generated.ts 只收录「朴素写法」的
                   setting-name 纯文本（含 {{ }} 或带额外属性的会被整条跳过，搜索「开机自启动 /
                   登录时启动」就找不到这一项），故把条件挂在 template 上而不是 span 上 -->
              <!-- settings-index:mac-only -->
              <template v-if="IS_MAC"><span class="setting-name">登录时启动</span></template>
              <!-- settings-index:win-only -->
              <template v-else><span class="setting-name">开机自动启动</span></template>
              <span class="setting-desc">{{ autostartDesc }}</span>
              <span v-if="autostartFailed" class="autostart-warn">
                ⚠ {{ autostartWord }}已失效：{{ autostartFailReason }}
                <button type="button" class="autostart-repair" :disabled="autostartBusy" @click="repairAutostart">
                  重新启用
                </button>
              </span>
            </div>
            <button
              class="toggle"
              role="switch"
              type="button"
              :aria-checked="store.state.config.run_at_startup"
              :class="{ on: store.state.config.run_at_startup }"
              :disabled="autostartBusy"
              @click="onToggleAutostart"
            >
              <span class="toggle-knob"></span>
            </button>
          </div>
          <div class="setting-row">
            <div class="setting-info">
              <span class="setting-name">通知驻留时长</span>
              <span class="setting-desc">右下角提醒弹窗停留多少秒后自动消失（1–60 秒，默认 5 秒）；鼠标点一下可立即关掉</span>
            </div>
            <div class="num-edit with-unit">
              <input
                v-model.number="noticeSeconds"
                class="num-input"
                type="number"
                min="1"
                max="60"
                step="1"
                aria-label="通知驻留时长（秒）"
                @change="commitNoticeDuration"
              />
              <span class="num-unit">秒</span>
            </div>
          </div>
        </section>

        <AppLockSettings />

        <section id="sv-sec-ball" class="sv-sec" aria-label="悬浮球">
          <h3 class="sv-sec-title">悬浮球</h3>

          <div class="setting-row">
            <div class="setting-info">
              <span class="setting-name">桌面悬浮球</span>
              <span class="setting-desc">主窗口隐藏/最小化时在桌面显示悬浮球（可开启下方「与主窗口同时显示」常驻）：单击展开环形快捷菜单，双击显示主窗口，右键快捷菜单，可拖拽，贴边自动隐藏一半</span>
            </div>
            <button
              class="toggle"
              role="switch"
              type="button"
              :aria-checked="store.state.config.floating_ball_enabled"
              :class="{ on: store.state.config.floating_ball_enabled }"
              @click="onToggleFloatingBall"
            >
              <span class="toggle-knob"></span>
            </button>
          </div>

          <div class="setting-row">
            <div class="setting-info">
              <span class="setting-name">悬浮球贴边自动隐藏</span>
              <span class="setting-desc">拖到屏幕边缘附近松手时自动半隐：球体贴边只露出一半，鼠标悬停时完整滑出，移开再隐回</span>
            </div>
            <button
              class="toggle"
              role="switch"
              type="button"
              :aria-checked="store.state.config.floating_ball_auto_hide"
              :class="{ on: store.state.config.floating_ball_auto_hide }"
              :disabled="!store.state.config.floating_ball_enabled"
              @click="onToggleFloatingBallAutoHide"
            >
              <span class="toggle-knob"></span>
            </button>
          </div>

          <div class="setting-row">
            <div class="setting-info">
              <span class="setting-name">与主窗口同时显示</span>
              <span class="setting-desc">开启后悬浮球常驻桌面：主窗口显示时也不隐藏，单击球仍可展开菜单</span>
            </div>
            <button
              class="toggle"
              role="switch"
              type="button"
              :aria-checked="store.state.config.floating_ball_with_main"
              :class="{ on: store.state.config.floating_ball_with_main }"
              :disabled="!store.state.config.floating_ball_enabled"
              @click="onToggleFloatingBallWithMain"
            >
              <span class="toggle-knob"></span>
            </button>
          </div>

          <div class="setting-row">
            <div class="setting-info">
              <span class="setting-name">静止时保持转动</span>
              <span class="setting-desc">开启后悬浮球静止时陀螺环持续旋转、粒子满帧渲染（观感更炫酷，笔记本更耗电发热）；关闭则静止时暂停自旋并降到 24fps 省电，交互时立即恢复</span>
            </div>
            <button
              class="toggle"
              role="switch"
              type="button"
              :aria-checked="store.state.config.floating_ball_idle_spin"
              :class="{ on: store.state.config.floating_ball_idle_spin }"
              :disabled="!store.state.config.floating_ball_enabled"
              @click="onToggleFloatingBallIdleSpin"
            >
              <span class="toggle-knob"></span>
            </button>
          </div>

          <div class="setting-row fb-btn-row">
            <div class="setting-info">
              <span class="setting-name">环形菜单按钮</span>
              <span class="setting-desc">单击悬浮球展开的按钮集合（最多 {{ FLOATING_BALL_MAX_BUTTONS }} 个）：下方按钮点击添加，已选中的可上移/下移/移除。「AI 对话」按「AI 助手 → 以独立窗口打开」的设置决定唤起独立小窗还是主窗抽屉</span>
            </div>
            <div class="fb-btn-cfg">
              <div class="fb-btn-list">
                <span v-for="(id, i) in ballButtons" :key="id" class="fb-chip">
                  {{ FLOATING_BALL_BUTTONS[id]?.label ?? id }}
                  <button type="button" class="fb-chip-btn" :disabled="i === 0" aria-label="上移" @click="moveBallButton(i, -1)">↑</button>
                  <button type="button" class="fb-chip-btn" :disabled="i === ballButtons.length - 1" aria-label="下移" @click="moveBallButton(i, 1)">↓</button>
                  <button type="button" class="fb-chip-btn fb-chip-remove" aria-label="移除" @click="removeBallButton(id)">×</button>
                </span>
                <span v-if="ballButtons.length === 0" class="fb-chip-empty">未配置（悬浮球仅支持拖拽/双击）</span>
              </div>
              <div class="fb-btn-add">
                <button
                  v-for="(meta, id) in FLOATING_BALL_BUTTONS"
                  :key="id"
                  type="button"
                  class="fb-chip-add"
                  :disabled="ballButtons.includes(id) || ballButtons.length >= FLOATING_BALL_MAX_BUTTONS"
                  @click="addBallButton(id)"
                >
                  + {{ meta.label }}
                </button>
              </div>
            </div>
          </div>
        </section>

        <!-- macOS 隐私权限：辅助功能（剪贴板自动粘贴）与屏幕录制（截图/GIF）都只能由
             用户在系统设置里授予，应用只能查询状态 + 跳转面板。放这里是因为用户「按了
             没反应」时第一反应是来设置里找开关。 -->
        <section v-if="IS_MAC" id="sv-sec-permissions" class="sv-sec" aria-label="系统权限">
          <h3 class="sv-sec-title">系统权限</h3>
          <div class="setting-row">
            <div class="setting-info">
              <span class="setting-name">辅助功能</span>
              <span class="setting-desc">剪贴板浮层「复制后自动粘贴」需要（模拟 ⌘V）；未授权时内容仍在剪贴板里，手动 ⌘V 即可</span>
            </div>
            <div class="mac-perm-actions">
              <span class="mac-perm-state" :class="{ ok: macPerms?.accessibility && !macPermsFailed }">
                {{ macPermsFailed ? '查询失败' : macPerms?.accessibility ? '已授权' : '未授权' }}
              </span>
              <button class="ghost-btn" type="button" @click="openPrivacyPane('Privacy_Accessibility')">
                打开系统设置
              </button>
            </div>
          </div>
          <div class="setting-row">
            <div class="setting-info">
              <span class="setting-name">屏幕录制</span>
              <span class="setting-desc">截图、GIF 录屏与贴图需要；未授权时采集会失败（首次触发时系统也会自动询问）</span>
            </div>
            <div class="mac-perm-actions">
              <span class="mac-perm-state" :class="{ ok: macPerms?.screen_recording && !macPermsFailed }">
                {{ macPermsFailed ? '查询失败' : macPerms?.screen_recording ? '已授权' : '未授权' }}
              </span>
              <button class="ghost-btn" type="button" @click="openPrivacyPane('Privacy_ScreenCapture')">
                打开系统设置
              </button>
            </div>
          </div>
          <div class="setting-row">
            <div class="setting-info">
              <span class="setting-desc">
                授权后需要重启应用才完全生效。首次截图/录屏时系统也会自动弹出授权请求。
              </span>
            </div>
            <button class="ghost-btn" type="button" @click="refreshMacPerms">刷新状态</button>
          </div>
        </section>

        <section id="sv-sec-shortcut" class="sv-sec" aria-label="快捷键">
          <h3 class="sv-sec-title">快捷键</h3>
          <div class="setting-row shortcut-row">
            <div class="setting-info">
              <span class="setting-name">全局快捷键</span>
              <span class="setting-desc">支持手动输入或按键录入，无冲突自动保存；右侧开关可临时禁用（保留键值）</span>
            </div>
            <div class="shortcut-edit" :class="{ off: !store.state.config.global_shortcut_enabled }">
              <div class="shortcut-input-wrap">
                <Keyboard :size="14" :stroke-width="2" class="shortcut-icon" />
                <input
                  ref="shortcutInputRef"
                  :value="shortcutDisplay"
                  @input="onShortcutInput"
                  @focus="onShortcutFocus"
                  class="shortcut-input"
                  type="text"
                  spellcheck="false"
                  :readonly="shortcutListening"
                  :placeholder="PH_GLOBAL"
                  @keydown="onShortcutKeydown"
                  @keydown.enter="commitShortcut"
                  @blur="onShortcutBlur"
                />
                <button class="shortcut-record-btn" type="button" @click="startListeningShortcut">
                  {{ shortcutListening ? '按下组合键…' : '录入' }}
                </button>
              </div>
              <button
                class="toggle shortcut-toggle"
                role="switch"
                type="button"
                :aria-checked="store.state.config.global_shortcut_enabled"
                :class="{ on: store.state.config.global_shortcut_enabled }"
                :disabled="shortcutToggleBusy"
                :title="store.state.config.global_shortcut_enabled ? '点击禁用该快捷键' : '点击启用该快捷键'"
                @click="toggleShortcutEnabled('main')"
              >
                <span class="toggle-knob"></span>
              </button>
            </div>
          </div>
          <p v-if="shortcutError" class="shortcut-error">{{ shortcutError }}</p>

          <div class="setting-row shortcut-row">
            <div class="setting-info">
              <span class="setting-name">剪贴板呼出快捷键</span>
              <span class="setting-desc">任何应用中一键唤起剪贴板历史浮层；右侧开关可临时禁用（保留键值）</span>
            </div>
            <div class="shortcut-edit" :class="{ off: !store.state.config.clipboard_shortcut_enabled }">
              <div class="shortcut-input-wrap">
                <Keyboard :size="14" :stroke-width="2" class="shortcut-icon" />
                <input
                  ref="clipInputRef"
                  :value="clipShortcutDisplay"
                  @input="onClipShortcutInput"
                  @focus="onClipShortcutFocus"
                  class="shortcut-input"
                  type="text"
                  spellcheck="false"
                  :readonly="clipListening"
                  :placeholder="PH_CLIPBOARD"
                  @keydown="onClipShortcutKeydown"
                  @keydown.enter="commitClipShortcut"
                  @blur="onClipShortcutBlur"
                />
                <button class="shortcut-record-btn" type="button" @click="startListenClipShortcut">
                  {{ clipListening ? '按下组合键…' : '录入' }}
                </button>
              </div>
              <button
                class="toggle shortcut-toggle"
                role="switch"
                type="button"
                :aria-checked="store.state.config.clipboard_shortcut_enabled"
                :class="{ on: store.state.config.clipboard_shortcut_enabled }"
                :disabled="shortcutToggleBusy"
                :title="store.state.config.clipboard_shortcut_enabled ? '点击禁用该快捷键' : '点击启用该快捷键'"
                @click="toggleShortcutEnabled('clipboard')"
              >
                <span class="toggle-knob"></span>
              </button>
            </div>
          </div>
          <p v-if="clipError" class="shortcut-error">{{ clipError }}</p>

          <div class="setting-row shortcut-row">
            <div class="setting-info">
              <span class="setting-name">搜索呼出快捷键</span>
              <span class="setting-desc">任何应用中一键唤起全局搜索；弹窗内的快捷键提示也会随之更新；右侧开关可临时禁用（保留键值）</span>
            </div>
            <div class="shortcut-edit" :class="{ off: !store.state.config.search_shortcut_enabled }">
              <div class="shortcut-input-wrap">
                <Keyboard :size="14" :stroke-width="2" class="shortcut-icon" />
                <input
                  ref="searchInputRef"
                  :value="searchShortcutDisplay"
                  @input="onSearchShortcutInput"
                  @focus="onSearchShortcutFocus"
                  class="shortcut-input"
                  type="text"
                  spellcheck="false"
                  :readonly="searchListening"
                  :placeholder="PH_SEARCH"
                  @keydown="onSearchShortcutKeydown"
                  @keydown.enter="commitSearchShortcut"
                  @blur="onSearchShortcutBlur"
                />
                <button class="shortcut-record-btn" type="button" @click="startListenSearchShortcut">
                  {{ searchListening ? '按下组合键…' : '录入' }}
                </button>
              </div>
              <button
                class="toggle shortcut-toggle"
                role="switch"
                type="button"
                :aria-checked="store.state.config.search_shortcut_enabled"
                :class="{ on: store.state.config.search_shortcut_enabled }"
                :disabled="shortcutToggleBusy"
                :title="store.state.config.search_shortcut_enabled ? '点击禁用该快捷键' : '点击启用该快捷键'"
                @click="toggleShortcutEnabled('search')"
              >
                <span class="toggle-knob"></span>
              </button>
            </div>
          </div>
          <p v-if="searchError" class="shortcut-error">{{ searchError }}</p>

          <div class="setting-row shortcut-row">
            <div class="setting-info">
              <span class="setting-name">AI 对话呼出快捷键</span>
              <span class="setting-desc">任何应用中一键唤起 AI 对话（形态由「AI 助手」里的开关决定）；右侧开关可临时禁用（保留键值）</span>
            </div>
            <div class="shortcut-edit" :class="{ off: !store.state.config.chat_shortcut_enabled }">
              <div class="shortcut-input-wrap">
                <Keyboard :size="14" :stroke-width="2" class="shortcut-icon" />
                <input
                  ref="chatInputRef"
                  :value="chatShortcutDisplay"
                  @input="onChatShortcutInput"
                  @focus="onChatShortcutFocus"
                  class="shortcut-input"
                  type="text"
                  spellcheck="false"
                  :readonly="chatListening"
                  :placeholder="PH_CHAT"
                  @keydown="onChatShortcutKeydown"
                  @keydown.enter="commitChatShortcut"
                  @blur="onChatShortcutBlur"
                />
                <button class="shortcut-record-btn" type="button" @click="startListenChatShortcut">
                  {{ chatListening ? '按下组合键…' : '录入' }}
                </button>
              </div>
              <button
                class="toggle shortcut-toggle"
                role="switch"
                type="button"
                :aria-checked="store.state.config.chat_shortcut_enabled"
                :class="{ on: store.state.config.chat_shortcut_enabled }"
                :disabled="shortcutToggleBusy"
                :title="store.state.config.chat_shortcut_enabled ? '点击禁用该快捷键' : '点击启用该快捷键'"
                @click="toggleShortcutEnabled('chat')"
              >
                <span class="toggle-knob"></span>
              </button>
            </div>
          </div>
          <p v-if="chatError" class="shortcut-error">{{ chatError }}</p>

          <div class="setting-row shortcut-row">
            <div class="setting-info">
              <span class="setting-name">速记呼出快捷键</span>
              <span class="setting-desc">任何应用中一键呼出主窗并新建速记；右侧开关可临时禁用（保留键值）</span>
            </div>
            <div class="shortcut-edit" :class="{ off: !store.state.config.notes_shortcut_enabled }">
              <div class="shortcut-input-wrap">
                <Keyboard :size="14" :stroke-width="2" class="shortcut-icon" />
                <input
                  ref="notesInputRef"
                  :value="notesShortcutDisplay"
                  @input="onNotesShortcutInput"
                  @focus="onNotesShortcutFocus"
                  class="shortcut-input"
                  type="text"
                  spellcheck="false"
                  :readonly="notesListening"
                  :placeholder="PH_NOTES"
                  @keydown="onNotesShortcutKeydown"
                  @keydown.enter="commitNotesShortcut"
                  @blur="onNotesShortcutBlur"
                />
                <button class="shortcut-record-btn" type="button" @click="startListenNotesShortcut">
                  {{ notesListening ? '按下组合键…' : '录入' }}
                </button>
              </div>
              <button
                class="toggle shortcut-toggle"
                role="switch"
                type="button"
                :aria-checked="store.state.config.notes_shortcut_enabled"
                :class="{ on: store.state.config.notes_shortcut_enabled }"
                :disabled="shortcutToggleBusy"
                :title="store.state.config.notes_shortcut_enabled ? '点击禁用该快捷键' : '点击启用该快捷键'"
                @click="toggleShortcutEnabled('notes')"
              >
                <span class="toggle-knob"></span>
              </button>
            </div>
          </div>
          <p v-if="notesError" class="shortcut-error">{{ notesError }}</p>

          <div class="setting-row shortcut-row">
            <div class="setting-info">
              <span class="setting-name">截图呼出快捷键</span>
              <span class="setting-desc">任何应用中框选屏幕区域直接出图（存 captures 目录 + 自动复制剪贴板）；右侧开关可临时禁用（保留键值）</span>
            </div>
            <div class="shortcut-edit" :class="{ off: !store.state.config.shot_shortcut_enabled }">
              <div class="shortcut-input-wrap">
                <Keyboard :size="14" :stroke-width="2" class="shortcut-icon" />
                <input
                  ref="shotInputRef"
                  :value="shotShortcutDisplay"
                  @input="onShotShortcutInput"
                  @focus="onShotShortcutFocus"
                  class="shortcut-input"
                  type="text"
                  spellcheck="false"
                  :readonly="shotListening"
                  :placeholder="PH_SHOT"
                  @keydown="onShotShortcutKeydown"
                  @keydown.enter="commitShotShortcut"
                  @blur="onShotShortcutBlur"
                />
                <button class="shortcut-record-btn" type="button" @click="startListenShotShortcut">
                  {{ shotListening ? '按下组合键…' : '录入' }}
                </button>
              </div>
              <button
                class="toggle shortcut-toggle"
                role="switch"
                type="button"
                :aria-checked="store.state.config.shot_shortcut_enabled"
                :class="{ on: store.state.config.shot_shortcut_enabled }"
                :disabled="shortcutToggleBusy"
                :title="store.state.config.shot_shortcut_enabled ? '点击禁用该快捷键' : '点击启用该快捷键'"
                @click="toggleShortcutEnabled('shot')"
              >
                <span class="toggle-knob"></span>
              </button>
            </div>
          </div>
          <p v-if="shotError" class="shortcut-error">{{ shotError }}</p>
          <p class="setting-desc shot-gif-hint">需要录 GIF？按截图快捷键框选区域后，在调整态工具条里点场记板按钮即可，无需单独快捷键。</p>

          <!-- 扩展快捷键（docs/extension-shortcut-plan.md）：没有任何扩展声明时整组不渲染（不给空标题）。
               行是动态数据，gen-settings-index 不会提到它——搜「快捷键」到本分区即可 -->
          <template v-if="extShortcutGroups.length">
            <h4 class="ext-shortcut-title">扩展快捷键</h4>
            <p class="setting-desc ext-shortcut-desc">扩展声明的全局快捷键在此统一管理：点键位或「录入」改键，右侧开关可单独禁用，改过的可恢复默认；与宿主或其它扩展冲突的键不会生效，红字说明原因</p>
            <div v-for="g in extShortcutGroups" :key="g.ext_id" class="ext-shortcut-group">
              <div v-for="s in g.shortcuts" :key="s.action_id" class="setting-row shortcut-row">
                <div class="setting-info">
                  <span class="setting-name">{{ g.ext_name }} · {{ s.title }}</span>
                  <span v-if="s.reason" class="ext-shortcut-reason">{{ s.reason }}</span>
                  <span v-else-if="s.state === 'unbound'" class="setting-desc">该动作还没有快捷键，点「设置」录一个</span>
                  <span v-else-if="s.surface === 'background'" class="setting-desc">后台动作：不打开界面，只通知扩展（扩展需有打开着的页面，否则按键会提示未运行）</span>
                  <span v-else class="setting-desc">在任何应用中按下即打开该扩展动作</span>
                </div>
                <div class="shortcut-edit" :class="{ off: s.state === 'disabled' }">
                  <div class="shortcut-input-wrap">
                    <Keyboard :size="14" :stroke-width="2" class="shortcut-icon" />
                    <input
                      v-if="isRecording(g.ext_id, s.action_id)"
                      :ref="setExtRecInput"
                      :value="extRecDisplay"
                      class="shortcut-input"
                      type="text"
                      spellcheck="false"
                      readonly
                      placeholder="按下组合键…"
                      @keydown="onExtRecKeydown"
                      @blur="onExtRecBlur"
                    />
                    <span
                      v-else
                      class="shortcut-static"
                      :class="{ muted: !s.effective_key, conflict: s.state === 'conflict' || s.state === 'invalid' }"
                      :title="s.effective_key ? '点击重新录入' : '点击设置快捷键'"
                      @click="startRecordExt(g, s)"
                    >{{ s.effective_key ? formatShortcutForDisplay(s.effective_key) : '未设置' }}</span>
                    <button class="shortcut-record-btn" type="button" @click="startRecordExt(g, s)">
                      {{ isRecording(g.ext_id, s.action_id) ? '按下组合键…' : (s.effective_key ? '录入' : '设置') }}
                    </button>
                  </div>
                  <button
                    v-if="s.customized"
                    class="ext-shortcut-reset"
                    type="button"
                    title="恢复默认键位"
                    @click="resetExtShortcut(g, s)"
                  >
                    <RotateCcw :size="13" :stroke-width="2" />
                  </button>
                  <button
                    class="toggle shortcut-toggle"
                    role="switch"
                    type="button"
                    :aria-checked="s.state !== 'disabled'"
                    :class="{ on: s.state !== 'disabled' }"
                    :disabled="extShortcutBusy || s.state === 'unbound'"
                    :title="s.state !== 'disabled' ? '点击禁用该快捷键' : '点击启用该快捷键'"
                    @click="toggleExtShortcut(g, s)"
                  >
                    <span class="toggle-knob"></span>
                  </button>
                </div>
              </div>
            </div>
            <p v-if="extRecError" class="shortcut-error">{{ extRecError }}</p>
          </template>
        </section>
</template>
