import { computed, nextTick, ref } from 'vue'
import { isTauri } from '../api/tauri'
import { reportClientError } from '../utils/error-report'
import { formatShortcutForDisplay, formatShortcutForRecorder, IS_MAC } from '../utils/platform'
import {
  formatShortcutTokens,
  modifierTokenFromEvent,
  shortcutKeyFromEvent,
  validateShortcutTokens,
} from '../utils/shortcutKeys'

/**
 * 快捷键录入（录制）共用逻辑：设置页的 5 个可自定义快捷键（主窗显隐 / 剪贴板 /
 * 全局搜索 / AI 对话 / 速记）共用，避免五套几乎相同的状态/函数重复维护。
 * 支持手动输入 + 按键录制，失焦/回车自动保存。
 *
 * 按键归一与合法性校验抽在 utils/shortcutKeys.ts（纯函数、带单测），这里只管状态机：
 * 修饰键按下只累积显示，主键按下即定稿并保存；录到不合法组合时给出可读提示并还原，
 * 绝不把坏值落盘（旧实现会把裸空格存成全局快捷键，见该文件的实测说明）。
 *
 * `value` / `saved` 始终是**提交给后端的规范串**（如 CommandOrControl+Shift+K），
 * 展示层单独由 `display` 计算（见下），绝不把平台别名或符号存进 value。
 */

export interface ShortcutRecorderOptions {
  /** 初始值（规范串，如 CommandOrControl+Shift+K） */
  initial: string
  /** 用于 toast / 错误上报文案，如「全局快捷键」 */
  label: string
  /** 保存回调：返回后端归一化后的最终值 */
  save: (value: string) => Promise<string>
  showToast: (msg: string) => void
}

export function useShortcutRecorder(options: ShortcutRecorderOptions) {
  const { initial, label, save, showToast } = options
  const value = ref(initial)
  const saved = ref(initial)
  const error = ref('')
  const listening = ref(false)
  const saving = ref(false)
  const previous = ref('')
  const inputRef = ref<HTMLInputElement | null>(null)
  const pressedKeys = ref(new Set<string>())
  const normalized = computed(() => value.value.trim())
  /** 输入框是否聚焦：聚焦时展示「可直接手改的规范写法」，失焦后回到平台展示写法 */
  const focused = ref(false)

  /**
   * 输入框展示文本（`value` 始终是提交给后端的配置值，展示层单独算，绝不把符号存进 value）：
   * - 录制中  → 逐段拼接（`⌘ + Shift + K`），边按边看得到已攒的修饰键；
   * - 聚焦中  → 原样规范写法（`CommandOrControl+Shift+K`），保证手动输入敲进去的就是后端认的词；
   * - 其余    → 平台展示写法（mac `⇧⌘K` / Windows `Ctrl+Shift+K`）。
   * 聚焦时不做美化还有一个硬原因：每次按键都重排文本会把光标顶到末尾，手输完全没法用。
   */
  const display = computed(() => {
    if (listening.value) {
      // macOS：录制中逐段显示（`⌘ + Shift + K`）；Windows 保持旧样（`Ctrl+Shift` 紧排，无空格）
      return IS_MAC ? formatShortcutForRecorder(value.value, IS_MAC) : formatShortcutForDisplay(value.value, IS_MAC)
    }
    // macOS 聚焦时露规范串（别名符号敲不进去）；Windows 仍显示 Ctrl+…（与改前一致，
    // 不能把 CommandOrControl 这种内部 token 暴露给 Windows 用户）。
    if (focused.value) return IS_MAC ? value.value : formatShortcutForDisplay(value.value, IS_MAC)
    return formatShortcutForDisplay(value.value, IS_MAC)
  })

  /** 输入框内容同步回 value（模板用 :value + @input 而非 v-model，原因见 display） */
  function onInput(e: Event) {
    value.value = (e.target as HTMLInputElement).value
  }

  function onFocus() {
    focused.value = true
  }

  async function commit() {
    if (!isTauri() || saving.value) return
    // 手工输入可能是任意写法（mac 上的别名「Cmd+K」、修饰键乱序、大小写不一）：
    // 先归一成插件认的规范串再校验/保存，展示层的别名也由此回到 CommandOrControl。
    // 单独一个空格/字母存进去就是全局劫持该按键，校验同样不能免
    const tokens = normalized.value.split('+').map((p) => p.trim()).filter(Boolean)
    const v = formatShortcutTokens(tokens)
    if (!v || v === formatShortcutTokens(saved.value.split('+').map((p) => p.trim()).filter(Boolean))) {
      error.value = ''
      return
    }
    const invalid = validateShortcutTokens(tokens)
    if (invalid) {
      error.value = invalid
      value.value = saved.value
      return
    }
    saving.value = true
    error.value = ''
    try {
      const savedValue = await save(v)
      saved.value = savedValue
      value.value = savedValue
      showToast(`${label}已更新为 ${formatShortcutForDisplay(saved.value)}`)
    } catch (e) {
      error.value = String(e)
      void reportClientError(`设置${label}失败`, e)
    } finally {
      saving.value = false
    }
  }

  function startListening() {
    previous.value = value.value
    listening.value = true
    value.value = ''
    error.value = ''
    pressedKeys.value = new Set()
    void nextTick(() => inputRef.value?.focus())
  }

  function cancelListening() {
    listening.value = false
    pressedKeys.value = new Set()
    value.value = previous.value
  }

  function onBlur() {
    focused.value = false
    if (listening.value) {
      // 录制中焦点离开：取消录制并恢复原值
      cancelListening()
      return
    }
    void commit()
  }

  function onKeydown(e: KeyboardEvent) {
    if (!listening.value) return
    e.preventDefault()
    e.stopPropagation()
    if (e.key === 'Escape') {
      cancelListening()
      return
    }
    // 修饰键先判：它们不该走「物理键位 → 主键」那条归一，否则 Control/Shift 会被
    // shortcutKeyFromEvent 当成无法识别的主键丢掉，Ctrl+空格 就退化成「裸空格」被拒
    const modifier = modifierTokenFromEvent(e, IS_MAC)
    if (modifier) {
      pressedKeys.value.add(modifier)
      value.value = formatShortcutTokens(pressedKeys.value)
      return
    }
    // 输入法组合态（中文选词中）的按键不是用户想录的快捷键，直接忽略：
    // 硬录下来会得到 "Ctrl+Process"，后端解析必然失败
    const token = shortcutKeyFromEvent(e)
    if (!token) return
    // 主键按下即完成录制（一个快捷键只有一个主键），避免后续按键污染组合
    const keys = new Set(pressedKeys.value)
    keys.add(token)
    const d = formatShortcutTokens(keys)
    const invalid = validateShortcutTokens(keys)
    if (invalid) {
      // 不保存、不留在录入态空等：还原成原值并说明原因（如「空格不能单独作快捷键」）
      error.value = invalid
      cancelListening()
      return
    }
    value.value = d
    listening.value = false
    pressedKeys.value = new Set()
    void commit()
  }

  return {
    value,
    /** 输入框应绑定的展示文本（见 display 的计算口径） */
    display,
    saved,
    error,
    listening,
    saving,
    inputRef,
    onInput,
    onFocus,
    commit,
    startListening,
    onBlur,
    onKeydown,
  }
}
