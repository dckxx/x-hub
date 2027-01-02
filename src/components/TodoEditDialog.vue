<script setup lang="ts">
import { computed, inject, onBeforeUnmount, ref, toRef, watch } from 'vue'
import { ExternalLink, ImagePlus, Link2, Paperclip, Plus, Trash2, X } from '@lucide/vue'
import { open } from '@tauri-apps/plugin-dialog'
import { convertFileSrc } from '@tauri-apps/api/core'
import { useStore } from '../stores/workbench'
import { useFocusTrap } from '../composables/useFocusTrap'
import { tauriApi } from '../api/tauri'
import type { RepeatEndMode, RepeatMode, RepeatUnit, Todo, TodoAttachment } from '../api/tauri'
import { addDays, nextMonday, repeatEndLabel, repeatLabel } from '../utils/todoSchedule'
import { formatShortcutForDisplay } from '../utils/platform'
import TodoDateTimeField from './TodoDateTimeField.vue'
import AppSelect, { type AppSelectOption } from './AppSelect.vue'

/**
 * 待办编辑弹层：标题 / 描述（轻量 Markdown）/ 标签 / 置顶 / 周期 / 截止与提醒。
 * 周期规则的**权威解释在 Rust 侧**（`todo_recurrence.rs`），这里只收集参数并落库；
 * 预览文案由 `repeatLabel` 生成，与后端规则保持同一套命名。
 */
const props = defineProps<{
  visible: boolean
  /** null = 新建（此时用 presetDueMs 预填截止） */
  todo: Todo | null
  presetDueMs?: number | null
}>()

const emit = defineEmits<{ close: []; saved: [] }>()

const store = useStore()
/** 轻提示（宿主提供；独立使用时为 noop） */
const showToast = inject<(msg: string, action?: { label: string; onClick: () => void }) => void>(
  'showToast',
  () => {},
)

/** 焦点陷阱：Tab 循环留在弹层内（与其它弹窗同一口径） */
const cardRef = ref<HTMLElement | null>(null)
useFocusTrap(toRef(props, 'visible'), cardRef)

const title = ref('')
/** 描述长度上限：与后端 repo::todo::MAX_DESCRIPTION_LEN 对齐（超了后端会报错拒写） */
const DESC_MAX = 200
const description = ref('')
const pinned = ref(false)
const tagIds = ref<number[]>([])
const repeatMode = ref<RepeatMode>('once')
const repeatEvery = ref(1)
const repeatUnit = ref<RepeatUnit>('day')
const weekdayMask = ref(0)
const monthDay = ref(1)
const monthNthMode = ref<'day' | 'nth'>('day')
const monthNth = ref(1)
const monthNthWeekday = ref(0)
const endMode = ref<RepeatEndMode>('never')
const endAtMs = ref<number | null>(null)
const repeatCount = ref(1)
const dueMs = ref<number | null>(null)
const remindMs = ref<number | null>(null)
/** 提醒通知方式（仅设了提醒时间时可选；''=老数据按 popup 处理） */
const notifyMode = ref('popup')
const NOTIFY_MODE_OPTIONS: AppSelectOption[] = [
  { value: 'both', label: '弹窗 + 声音' },
  { value: 'popup', label: '仅弹窗（默认）' },
  { value: 'sound', label: '仅声音' },
  { value: 'none', label: '静默' },
]
function normalizeNotifyMode(v: string | undefined): string {
  return v === 'both' || v === 'popup' || v === 'sound' || v === 'none' ? v : 'popup'
}
const duePresets = ref<Array<{ label: string; ms: number }>>([])
const newTagName = ref('')
const busy = ref(false)

const WEEKDAYS = ['一', '二', '三', '四', '五', '六', '日'] as const
const PRESET_MODES: Array<{ mode: RepeatMode; label: string }> = [
  { mode: 'once', label: '不重复' },
  { mode: 'daily', label: '每天' },
  { mode: 'weekdays', label: '每个工作日' },
  { mode: 'weekly', label: '每周' },
  { mode: 'monthly', label: '每月' },
  { mode: 'yearly', label: '每年' },
  { mode: 'custom', label: '自定义…' },
]

// 下拉一律用系统通用组件 AppSelect（见 DESIGN.md §5「下拉」），不用原生 <select>：
// 原生下拉的展开列表由系统绘制，配色/圆角/字号都不受主题控制。
const REPEAT_UNIT_OPTIONS: AppSelectOption[] = [
  { value: 'day', label: '天' },
  { value: 'week', label: '周' },
  { value: 'month', label: '个月' },
  { value: 'year', label: '年' },
]
const MONTH_NTH_MODE_OPTIONS: AppSelectOption[] = [
  { value: 'day', label: '每月第几天' },
  { value: 'nth', label: '每月第几个星期几' },
]
const MONTH_NTH_OPTIONS: AppSelectOption[] = [
  { value: '1', label: '第 1 个' },
  { value: '2', label: '第 2 个' },
  { value: '3', label: '第 3 个' },
  { value: '4', label: '第 4 个' },
  { value: '5', label: '第 5 个' },
  { value: '-1', label: '最后一个' },
]
const WEEKDAY_SELECT_OPTIONS: AppSelectOption[] = WEEKDAYS.map((w, i) => ({
  value: String(i),
  label: `星期${w}`,
}))
const END_MODE_OPTIONS: AppSelectOption[] = [
  { value: 'never', label: '永不结束' },
  { value: 'until', label: '到某日结束' },
  { value: 'count', label: '共 N 次' },
]

/** 默认截止：预设日期（新建）或 23:59 */
function defaultDue(): number | null {
  if (props.presetDueMs == null) return null
  const d = new Date(props.presetDueMs)
  d.setHours(23, 59, 0, 0)
  return d.getTime()
}

/** 某天 23:59 的时刻戳（截止快捷时间统一落在当天结束） */
function endOfDay(d: Date): number {
  const x = new Date(d)
  x.setHours(23, 59, 0, 0)
  return x.getTime()
}

/** 某天 hh:mm 的时刻戳（提醒快捷时间） */
function atTime(d: Date, h: number, m: number): number {
  const x = new Date(d)
  x.setHours(h, m, 0, 0)
  return x.getTime()
}

/** 本周六（今天是周六就是今天，周日则顺延到下周） */
function thisSaturday(from: Date): Date {
  const idx = (from.getDay() + 6) % 7 // 周一=0 … 周日=6
  return addDays(from, (5 - idx + 7) % 7)
}

/** 截止快捷时间：今天 / 明天 / 本周六 / 下周一 / 本月末 / 下月初，都落在当天 23:59 */
function buildDuePresets(): Array<{ label: string; ms: number }> {
  const now = new Date()
  return [
    { label: '今天', ms: endOfDay(now) },
    { label: '明天', ms: endOfDay(addDays(now, 1)) },
    { label: '本周六', ms: endOfDay(thisSaturday(now)) },
    { label: '下周一', ms: endOfDay(nextMonday(now)) },
    { label: '本月末', ms: endOfDay(new Date(now.getFullYear(), now.getMonth() + 1, 0)) },
    { label: '下月初', ms: endOfDay(new Date(now.getFullYear(), now.getMonth() + 1, 1)) },
  ]
}

/** 提醒快捷时间：跟着截止走的三档 + 两个绝对时刻 */
const remindPresets = computed(() => {
  const list: Array<{ label: string; ms: number }> = []
  if (dueMs.value != null) {
    list.push({ label: '同截止', ms: dueMs.value })
    list.push({ label: '提前 1 小时', ms: dueMs.value - 3_600_000 })
    list.push({ label: '提前 1 天', ms: dueMs.value - 86_400_000 })
  }
  const now = new Date()
  list.push({ label: '今天 09:00', ms: atTime(now, 9, 0) })
  list.push({ label: '明天 09:00', ms: atTime(addDays(now, 1), 9, 0) })
  return list
})

watch(
  () => props.visible,
  (on) => {
    if (!on) return
    const t = props.todo
    title.value = t?.title ?? ''
    description.value = t?.description ?? ''
    pinned.value = t?.pinned ?? false
    tagIds.value = t ? store.todoTagIds(t.id) : []
    repeatMode.value = (t?.repeat_mode as RepeatMode) ?? 'once'
    repeatEvery.value = t?.repeat_every ?? 1
    repeatUnit.value = (t?.repeat_unit as RepeatUnit) ?? 'day'
    weekdayMask.value = t?.repeat_weekdays ?? 0
    monthNthMode.value = t?.repeat_month_nth != null ? 'nth' : 'day'
    monthDay.value = t?.repeat_month_day ?? 1
    monthNth.value = t?.repeat_month_nth ?? 1
    monthNthWeekday.value = t?.repeat_weekdays ? Math.log2(t.repeat_weekdays & -t.repeat_weekdays) : 0
    endMode.value = (t?.repeat_end_mode as RepeatEndMode) ?? 'never'
    endAtMs.value = t?.repeat_end_at ?? null
    repeatCount.value = t?.repeat_count ?? 1
    dueMs.value = t ? t.due_at : defaultDue()
    remindMs.value = t ? t.remind_at : null
    notifyMode.value = normalizeNotifyMode(t?.remind_notify_mode)
    duePresets.value = buildDuePresets()
    newTagName.value = ''
    resetPending()
  },
)

const allTags = computed(() => store.state.todoTags)

/** 当前规则的可读预览（结束条件另附） */
const repeatPreview = computed(() => {
  const end = repeatEndLabel({
    repeat_end_mode: endMode.value === 'never' ? null : endMode.value,
    repeat_end_at: endAtMs.value,
    repeat_count: repeatCount.value,
  })
  const rule = {
    repeat_mode: repeatMode.value,
    repeat_every: repeatMode.value === 'custom' ? repeatEvery.value : null,
    repeat_unit: repeatMode.value === 'custom' ? repeatUnit.value : null,
    repeat_weekdays: weekdaysForSave(),
    repeat_month_day: repeatMode.value === 'monthly' && monthNthMode.value === 'day' ? monthDay.value : null,
    repeat_month_nth: repeatMode.value === 'monthly' && monthNthMode.value === 'nth' ? monthNth.value : null,
    due_at: dueMs.value,
  }
  const base = repeatLabel(rule)
  return base ? `${base}${end ? ` · ${end}` : ''}` : ''
})

function weekdaysForSave(): number | null {
  if (repeatMode.value === 'weekly') return weekdayMask.value || null
  if (repeatMode.value === 'custom' && repeatUnit.value === 'week') return weekdayMask.value || null
  if (repeatMode.value === 'monthly' && monthNthMode.value === 'nth') {
    return 1 << monthNthWeekday.value
  }
  return null
}

function toggleWeekday(i: number) {
  weekdayMask.value ^= 1 << i
}

const canSave = computed(() => title.value.trim() !== '' && !busy.value)

const repeatInvalid = computed(() => {
  // 周期规则的基准时刻就是「截止」的时分（Rust 侧按它滚动）。没有截止时间时后端
  // 既算不出下一轮、也拒绝「完成本轮」——勾选会永远失败，所以这里先拦住。
  if (repeatMode.value !== 'once' && dueMs.value == null)
    return '周期待办需要先设置「截止」时间（作为重复的基准时刻）'
  if (repeatMode.value === 'weekly' && weekdayMask.value === 0) return '每周至少要选一天'
  if (repeatMode.value === 'custom' && repeatEvery.value < 1) return '间隔至少为 1'
  if (repeatMode.value === 'custom' && repeatUnit.value === 'week' && weekdayMask.value === 0)
    return '按周重复至少要选一天'
  if (repeatMode.value === 'monthly' && monthNthMode.value === 'day' && (monthDay.value < 1 || monthDay.value > 31))
    return '每月日期取 1-31'
  if (endMode.value === 'until' && endAtMs.value == null) return '请选择结束日期'
  if (endMode.value === 'count' && repeatCount.value < 1) return '总次数至少为 1'
  return ''
})

async function addTag() {
  const name = newTagName.value.trim()
  if (!name) return
  try {
    const tag = await store.createTodoTag(name)
    if (tag && !tagIds.value.includes(tag.id)) tagIds.value.push(tag.id)
    newTagName.value = ''
  } catch {
    showToast('标签没能创建，请重试')
  }
}

function toggleTag(id: number) {
  const i = tagIds.value.indexOf(id)
  if (i >= 0) tagIds.value.splice(i, 1)
  else tagIds.value.push(id)
}

async function save() {
  const name = title.value.trim()
  if (!name) return
  busy.value = true
  try {
    const due = dueMs.value
    const remind = remindMs.value
    let id = props.todo?.id ?? null
    if (id == null) {
      const created = await store.createTodo(name)
      id = created.id
    } else {
      await store.updateTodo(id, name)
    }
    await store.setTodoDescription(id, description.value)
    await store.setTodoPinned(id, pinned.value)
    await store.setTodoTags(id, [...tagIds.value])
    // 子待办不写周期且**顺手清残留**：周期展开管线 parent_id IS NULL 直接忽略，界面也隐藏了
    // 周期区块（Q13 定案）；历史版本可能给子待办留过 repeat 字段，落一次 once 抹掉纯卫生
    if (isSub.value) {
      await store.setTodoRepeat(id, {
        mode: 'once',
        every: null,
        unit: null,
        weekdays: null,
        month_day: null,
        month_nth: null,
        end_mode: null,
        end_at: null,
        count: null,
      })
    } else {
      await store.setTodoRepeat(id, {
        mode: repeatMode.value,
        every: repeatMode.value === 'custom' ? repeatEvery.value : null,
        unit: repeatMode.value === 'custom' ? repeatUnit.value : null,
        weekdays: weekdaysForSave(),
        month_day: repeatMode.value === 'monthly' && monthNthMode.value === 'day' ? monthDay.value : null,
        month_nth: repeatMode.value === 'monthly' && monthNthMode.value === 'nth' ? monthNth.value : null,
        end_mode: endMode.value === 'never' ? null : endMode.value,
        end_at: endMode.value === 'until' ? endAtMs.value : null,
        count: endMode.value === 'count' ? repeatCount.value : null,
      })
    }
    await store.scheduleTodo(id, due, remind)
    if (remind != null) await store.setTodoNotifyMode(id, notifyMode.value)
    // 新建模式攒的暂存附件：条目已存在，统一收编落库。失败**必须照常关弹窗**——
    // 此时待办已建好，留在弹窗里再点保存会重复建一条；丢附件可重新编辑补，重复待办难收拾
    if (pendingAtts.value.length) {
      try {
        for (const p of pendingAtts.value) {
          if (p.kind === 'image') await store.addTodoImageData(id, p.dataB64 ?? '', p.ext ?? 'png')
          else await store.attachTodoFile(id, p.path ?? '')
        }
      } catch {
        showToast('待办已保存，但部分附件没能附上，请重新编辑添加')
      }
      resetPending()
    }
    emit('saved')
    emit('close')
  } catch {
    // 这几步是串行写入（建条目 → 描述 → 置顶 → 标签 → 周期 → 排期），中途失败会留下半成品：
    // 至少要让用户知道没存完，而不是弹层静默不动
    showToast('保存失败，部分改动可能没生效，请重试')
  } finally {
    busy.value = false
  }
}

async function remove() {
  if (props.todo == null) return
  try {
    await store.deleteTodo(props.todo.id)
    emit('saved')
    emit('close')
  } catch {
    showToast('删除失败，请重试')
  }
}

// ---- 附件（图片收编 / 文件引用；主/子待办都可用。行内轻量展示在 TodoRow）----
// 新建待办（props.todo == null）拿不到 todo_id：先攒在 pendingAtts（图片已读成 base64、
// 文件只记路径），save() 建条目后统一落库；取消关闭即丢弃，无任何落盘残留
const isSub = computed(() => props.todo?.parent_id != null)
const atts = computed(() => (props.todo ? store.state.todoAttachments[props.todo.id] ?? [] : []))
interface PendingAtt {
  key: number
  kind: 'image' | 'file'
  /** image：stage/粘贴得到的 base64 与归一化扩展名 */
  dataB64?: string
  ext?: string
  /** file：原始路径引用 */
  path?: string
  fileName: string
  mime: string
}
let pendingSeq = 0
const pendingAtts = ref<PendingAtt[]>([])
function resetPending() {
  pendingAtts.value = []
}
function removePending(p: PendingAtt) {
  pendingAtts.value = pendingAtts.value.filter((x) => x.key !== p.key)
}
const pendingImgSrc = (p: PendingAtt) => `data:image/${p.ext === 'jpg' ? 'jpeg' : p.ext};base64,${p.dataB64 ?? ''}`
/** 从原始路径取文件名：mac 用 `/`、Windows 用 `\`，跨平台同步来的另一侧路径
 *  也常出现（用户从 Windows 机器同步的待办），两种分隔符都算 */
function fileBaseName(path: string): string {
  return path.split(/[\\/]/).pop() ?? path
}

/** 粘贴快捷键显示名：按平台格式化成 mac ⌘V / Windows Ctrl+V */
const pasteKeyLabel = formatShortcutForDisplay('CommandOrControl+V')

function attTitle(a: TodoAttachment): string {
  if (a.kind === 'image') return `查看图片：${a.file_name}`
  return a.exists
    ? `打开文件：${a.file_name}（引用原路径，不复制副本）`
    : `原始路径不存在，可能已被移动或删除：${a.src_path}`
}

const IMAGE_FILTERS = [{ name: '图片', extensions: ['png', 'jpg', 'jpeg', 'webp', 'bmp', 'gif'] }]

async function pickImage() {
  try {
    const sel = await open({ multiple: false, filters: IMAGE_FILTERS })
    if (typeof sel !== 'string') return
    if (props.todo) {
      await store.importTodoImageFile(props.todo.id, sel)
      return
    }
    // 新建模式：读图暂存（不落盘），保存后统一收编
    const staged = await tauriApi.stageTodoImage(sel)
    pendingAtts.value.push({
      key: ++pendingSeq,
      kind: 'image',
      dataB64: staged.data_b64,
      ext: staged.ext,
      fileName: staged.file_name,
      mime: staged.mime,
    })
  } catch (e) {
    showToast(`图片导入失败：${String(e)}`)
  }
}

async function pickFile() {
  try {
    const sel = await open({ multiple: false })
    if (typeof sel !== 'string') return
    if (props.todo) {
      await store.attachTodoFile(props.todo.id, sel)
      return
    }
    pendingAtts.value.push({
      key: ++pendingSeq,
      kind: 'file',
      path: sel,
      fileName: fileBaseName(sel),
      mime: '',
    })
  } catch (e) {
    showToast(`文件附加失败：${String(e)}`)
  }
}

async function removeAtt(a: TodoAttachment) {
  try {
    await store.removeTodoAttachment(a.id)
  } catch (e) {
    showToast(`移除失败：${String(e)}`)
  }
}

async function openAtt(a: TodoAttachment) {
  try {
    await tauriApi.openTodoAttachment(a.id)
  } catch (e) {
    showToast(`打开失败：${String(e)}`)
  }
}

// ---- 弹窗内图片灯箱：已收编图片（convertFileSrc）与新建暂存图片（base64 data URL）统一预览；
// Esc / 点遮罩 / 关闭钮三种出口，与 TodoRow 灯箱同一交互口径。存档图额外给「打开原图」----
const lightbox = ref<{ src: string; name: string; attId: number | null } | null>(null)
function openPreview(src: string, name: string, attId: number | null = null) {
  lightbox.value = { src, name, attId }
}
function closePreview() {
  lightbox.value = null
}
async function openLightboxOriginal() {
  const lb = lightbox.value
  if (!lb?.attId) return
  try {
    await tauriApi.openTodoAttachment(lb.attId)
  } catch (e) {
    showToast(`打开失败：${String(e)}`)
  }
}
function onPreviewKeydown(e: KeyboardEvent) {
  if (e.key === 'Escape') closePreview()
}
watch(lightbox, (v) => {
  if (v) window.addEventListener('keydown', onPreviewKeydown)
  else window.removeEventListener('keydown', onPreviewKeydown)
})
onBeforeUnmount(() => window.removeEventListener('keydown', onPreviewKeydown))

/** 粘贴图片直附（mac 为 Cmd+V）：仅弹窗可见期间挂 window paste 监听（卸载/关弹窗即移除）。
 *  只拦 image 项，文本粘贴不受影响 */
function onPaste(e: ClipboardEvent) {
  const item = Array.from(e.clipboardData?.items ?? []).find((i) => i.type.startsWith('image/'))
  if (!item) return
  const file = item.getAsFile()
  if (!file) return
  e.preventDefault()
  const ext = (file.type.split('/')[1] || 'png').toLowerCase().replace('jpeg', 'jpg')
  const reader = new FileReader()
  reader.onload = async () => {
    try {
      const b64 = String(reader.result).split(',')[1] ?? ''
      if (props.todo) {
        await store.addTodoImageData(props.todo.id, b64, ext)
        return
      }
      pendingAtts.value.push({
        key: ++pendingSeq,
        kind: 'image',
        dataB64: b64,
        ext,
        fileName: file.name || `clipboard.${ext}`,
        mime: file.type,
      })
    } catch (err) {
      showToast(`图片导入失败：${String(err)}`)
    }
  }
  reader.readAsDataURL(file)
}
watch(
  () => props.visible,
  (v) => {
    if (v) window.addEventListener('paste', onPaste)
    else window.removeEventListener('paste', onPaste)
  },
)
// 视图卸载兜底（弹窗开着时切走待办视图）：paste 监听是 window 级，必须手动摘
onBeforeUnmount(() => window.removeEventListener('paste', onPaste))
</script>

<template>
  <Teleport to="body">
    <!-- 点遮罩不关：编辑项多（标签/周期/时刻字段），误触遮罩丢整表输入，只能走右上 × / 取消 -->
    <div v-if="visible" class="modal-mask">
      <div ref="cardRef" class="modal-card te-card" role="dialog" aria-modal="true" aria-label="编辑待办">
        <div class="te-head">
          <h2 class="te-title">{{ props.todo ? '编辑待办' : '新建待办' }}</h2>
          <button class="te-close" type="button" aria-label="关闭" @click="emit('close')">
            <X :size="15" :stroke-width="2" />
          </button>
        </div>

        <label class="te-field">
          <span class="te-lab">标题</span>
          <input v-model="title" class="te-input" placeholder="要做什么？" @keydown.enter="save" />
        </label>

        <label class="te-field">
          <span class="te-lab">
            描述 <i class="te-opt">轻量 Markdown · 勾选一律用子待办</i>
            <!-- 超长会被后端拒（最多 20k 字），这里直接卡住并给出计数 -->
            <i v-if="description.length > DESC_MAX * 0.8" class="te-count">
              {{ description.length }}/{{ DESC_MAX }}
            </i>
          </span>
          <textarea
            v-model="description"
            class="te-input te-textarea"
            rows="3"
            :maxlength="DESC_MAX"
            placeholder="补充说明（可选，鼠标移到列表里的这一行可查看）"
          ></textarea>
        </label>

        <div class="te-field">
          <span class="te-lab">标签 <i class="te-opt">待办专属，与笔记标签互不影响</i></span>
          <div class="te-chips">
            <button
              v-for="tag in allTags"
              :key="tag.id"
              type="button"
              class="te-chip"
              :class="{ on: tagIds.includes(tag.id) }"
              @click="toggleTag(tag.id)"
            >
              <i class="te-dot" :style="{ background: tag.color || 'var(--brand-500)' }"></i>{{ tag.name }}
            </button>
            <span class="te-newtag">
              <input
                v-model="newTagName"
                class="te-input te-newtag-input"
                placeholder="+ 新建标签"
                @keydown.enter.prevent="addTag"
              />
              <button v-if="newTagName.trim()" type="button" class="te-mini" @click="addTag">
                <Plus :size="12" :stroke-width="2" />
              </button>
            </span>
          </div>
        </div>

        <label class="te-inline">
          <input v-model="pinned" type="checkbox" />
          <span>置顶（与日期无关，固定在列表最顶部「置顶」区）</span>
        </label>

        <!-- 附件：主/子待办都可用；新建时先攒暂存（图已读入内存/文件记路径），保存后落库 -->
        <div class="te-field">
          <span class="te-lab">附件 <i class="te-opt">图片复制保存 · 文件仅记录原路径引用</i></span>
          <div v-if="atts.length || pendingAtts.length" class="te-atts">
            <!-- 暂存条目（仅新建模式）：图用 base64 预览、文件只显示名；点开无效，保存后即真附件 -->
            <span
              v-for="p in pendingAtts"
              :key="p.key"
              class="te-att"
              :title="p.kind === 'image' ? `保存待办后附加：${p.fileName}` : `保存待办后引用：${p.path}`"
            >
              <img
                v-if="p.kind === 'image'"
                class="te-att-img"
                :src="pendingImgSrc(p)"
                :alt="p.fileName"
                draggable="false"
                title="点击预览"
                @click="openPreview(pendingImgSrc(p), p.fileName)"
              />
              <span v-else class="te-att-file te-att-file-static">
                <Paperclip :size="11" :stroke-width="2" />
                <span class="te-att-name">{{ p.fileName }}</span>
              </span>
              <button class="te-att-del" type="button" title="移除" @click="removePending(p)">
                <Trash2 :size="11" :stroke-width="2" />
              </button>
            </span>
            <span v-for="a in atts" :key="a.id" class="te-att" :class="{ stale: !a.exists }" :title="attTitle(a)">
              <img
                v-if="a.kind === 'image'"
                class="te-att-img"
                :src="convertFileSrc(a.abs_path)"
                :alt="a.file_name"
                draggable="false"
                title="点击预览"
                @click="openPreview(convertFileSrc(a.abs_path), a.file_name, a.id)"
              />
              <button v-else type="button" class="te-att-file" @click="openAtt(a)">
                <Paperclip :size="11" :stroke-width="2" />
                <span class="te-att-name">{{ a.file_name }}</span>
              </button>
              <button
                class="te-att-del"
                type="button"
                :title="a.kind === 'image' ? '移除图片' : '移除引用'"
                @click="removeAtt(a)"
              >
                <Trash2 :size="11" :stroke-width="2" />
              </button>
            </span>
          </div>
          <div class="te-chips">
            <button type="button" class="te-chip" @click="pickImage">
              <ImagePlus :size="12" :stroke-width="2" />添加图片
            </button>
            <button type="button" class="te-chip" @click="pickFile">
              <Link2 :size="12" :stroke-width="2" />引用文件
            </button>
            <i class="te-opt">{{ pasteKeyLabel }} 可直接粘贴图片</i>
          </div>
          <i class="te-att-note">
            {{ props.todo
              ? '图片已复制保存到 x-hub 数据目录；文件仅记录原始路径引用，不复制副本，源文件移动或删除后会标记失效。'
              : '新建待办：先暂存在这里，保存后图片复制进数据目录、文件记录原始路径引用。' }}
          </i>
        </div>

        <div v-if="!isSub" class="te-field">
          <span class="te-lab">周期 <i class="te-opt">完成即滚到下一轮，不逐次留历史</i></span>
          <div class="te-chips">
            <button
              v-for="p in PRESET_MODES"
              :key="p.mode"
              type="button"
              class="te-chip"
              :class="{ on: repeatMode === p.mode }"
              @click="repeatMode = p.mode"
            >
              {{ p.label }}
            </button>
          </div>

          <div v-if="repeatMode === 'weekly' || (repeatMode === 'custom' && repeatUnit === 'week')" class="te-chips te-weekdays">
            <button
              v-for="(w, i) in WEEKDAYS"
              :key="w"
              type="button"
              class="te-chip te-wd"
              :class="{ on: weekdayMask & (1 << i) }"
              @click="toggleWeekday(i)"
            >
              {{ w }}
            </button>
          </div>

          <div v-if="repeatMode === 'custom'" class="te-row2">
            <div class="te-inline">
              <span class="te-sub">每</span>
              <input v-model.number="repeatEvery" type="number" min="1" max="99" class="te-input te-num" />
              <AppSelect
                fit-options
                class="te-select"
                :model-value="repeatUnit"
                :options="REPEAT_UNIT_OPTIONS"
                aria-label="重复单位"
                @update:model-value="repeatUnit = $event as RepeatUnit"
              />
            </div>
          </div>

          <div v-if="repeatMode === 'monthly'" class="te-row2">
            <AppSelect
              fit-options
              class="te-select"
              :model-value="monthNthMode"
              :options="MONTH_NTH_MODE_OPTIONS"
              aria-label="每月方式"
              @update:model-value="monthNthMode = $event as 'day' | 'nth'"
            />
            <template v-if="monthNthMode === 'day'">
              <input v-model.number="monthDay" type="number" min="1" max="31" class="te-input te-num" />
              <span class="te-sub">日（超出当月天数时取当月最后一天）</span>
            </template>
            <template v-else>
              <AppSelect
                fit-options
                class="te-select"
                :model-value="String(monthNth)"
                :options="MONTH_NTH_OPTIONS"
                aria-label="第几个星期几"
                @update:model-value="monthNth = Number($event)"
              />
              <AppSelect
                fit-options
                class="te-select"
                :model-value="String(monthNthWeekday)"
                :options="WEEKDAY_SELECT_OPTIONS"
                aria-label="星期几"
                @update:model-value="monthNthWeekday = Number($event)"
              />
            </template>
          </div>

          <div v-if="repeatMode !== 'once'" class="te-row2">
            <AppSelect
              fit-options
              class="te-select"
              :model-value="endMode"
              :options="END_MODE_OPTIONS"
              aria-label="结束条件"
              @update:model-value="endMode = $event as RepeatEndMode"
            />
            <input v-if="endMode === 'count'" v-model.number="repeatCount" type="number" min="1" class="te-input te-num" />
          </div>

          <TodoDateTimeField
            v-if="repeatMode !== 'once' && endMode === 'until'"
            v-model="endAtMs"
            label="结束日期"
            :presets="[]"
            date-only
            hint="含当天：结束日的实例仍会出现，之后不再滚动。"
          />

          <p v-if="repeatPreview" class="te-preview">规则：{{ repeatPreview }}</p>
          <p v-if="repeatInvalid" class="te-error">{{ repeatInvalid }}</p>
          <p v-if="repeatMode !== 'once'" class="te-opt">
            基准时刻取截止时间的时分；逾期未完成不补做历史，直接滚到最近一个未过的周期。
          </p>
        </div>

        <TodoDateTimeField
          v-model="dueMs"
          label="截止"
          :presets="duePresets"
        />
        <TodoDateTimeField
          v-model="remindMs"
          label="提醒"
          :presets="remindPresets"
          hint="不设提醒即不通知；到点后由后端弹系统通知。"
        />
        <div v-if="remindMs != null" class="te-notify-row">
          <span class="te-notify-label">提醒方式</span>
          <AppSelect
            fit-options
            v-model="notifyMode"
            :options="NOTIFY_MODE_OPTIONS"
            compact
            aria-label="提醒通知方式"
          />
        </div>

        <div class="te-foot">
          <button v-if="props.todo" type="button" class="te-btn te-btn--danger" @click="remove">
            <Trash2 :size="13" :stroke-width="2" />删除
          </button>
          <span class="te-spacer"></span>
          <button type="button" class="te-btn" @click="emit('close')">取消</button>
          <button
            type="button"
            class="te-btn te-btn--primary"
            :disabled="!canSave || !!repeatInvalid"
            @click="save"
          >
            保存
          </button>
        </div>
      </div>
    </div>
  </Teleport>
  <!-- 附件图片灯箱：预览已收编图（asset 协议）与新建暂存图（data URL） -->
  <Teleport to="body">
    <div v-if="lightbox" class="te-lightbox" @click.self="closePreview">
      <img :src="lightbox.src" :alt="lightbox.name" />
      <div class="te-lb-bar">
        <span class="te-lb-name">{{ lightbox.name }}</span>
        <button
          v-if="lightbox.attId != null"
          class="te-lb-btn"
          type="button"
          title="打开原图（系统查看器）"
          @click="openLightboxOriginal"
        >
          <ExternalLink :size="13" :stroke-width="2" />
        </button>
        <button class="te-lb-btn" type="button" title="关闭（Esc）" @click="closePreview">
          <X :size="14" :stroke-width="2.2" />
        </button>
      </div>
    </div>
  </Teleport>
</template>

<style scoped>
.te-card {
  width: 520px;
  max-height: calc(100vh - 80px);
  overflow: auto;
  padding: 18px 20px;
}
.te-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  margin-bottom: 14px;
}
.te-title {
  margin: 0;
  font-size: 0.92rem;
  font-weight: 700;
  color: var(--text-1);
}
.te-close {
  border: none;
  background: transparent;
  color: var(--text-3);
  cursor: pointer;
  display: inline-flex;
  padding: 4px;
  border-radius: var(--radius-sm);
}
.te-close:hover {
  background: var(--bg-card-soft);
  color: var(--text-1);
}
.te-field {
  display: block;
  margin-bottom: 12px;
}
/* 提醒方式行：标签在左、下拉在右，与时刻字段的行距一致 */
.te-notify-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  margin: -4px 0 12px;
}
.te-notify-label {
  font-size: 0.72rem;
  font-weight: 700;
  color: var(--text-3);
}
.te-lab {
  display: block;
  margin-bottom: 5px;
  font-size: 0.72rem;
  font-weight: 700;
  color: var(--text-3);
}
.te-opt {
  font-style: normal;
  font-weight: 400;
  color: var(--text-4);
}
/* 描述接近上限时的计数（接近才显示，平时不占视觉） */
.te-count {
  float: right;
  font-style: normal;
  font-weight: 500;
  color: var(--text-4);
  font-variant-numeric: tabular-nums;
}
.te-sub {
  font-size: 0.72rem;
  color: var(--text-4);
}
.te-input {
  width: 100%;
  padding: 6px 9px;
  font-size: 0.78rem;
  font-family: inherit;
  color: var(--text-1);
  background: var(--bg-card-soft);
  border: 1px solid var(--border-soft);
  border-radius: var(--radius-md);
  outline: none;
}
.te-input:focus {
  border-color: var(--brand-500);
}
.te-textarea {
  resize: vertical;
  line-height: 1.6;
}
.te-num {
  width: 70px;
  flex: 0 0 auto;
}
/* AppSelect 触发器：贴合弹层输入框的紧凑档（覆盖其默认 38px 高度）。
   AppSelect 的根是 fragment（触发器 + Teleport），父级 scoped class 落不到触发器上
   （Vue 只把父 scope id 给单一根元素），所以必须用 :deep() 穿透，见 DESIGN.md §5。 */
.te-row2 :deep(.te-select) {
  min-height: 0;
  padding: 6px 9px;
  font-size: 0.78rem;
  background: var(--bg-card-soft);
  width: auto;
  flex: 0 0 auto;
}
.te-chips {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}
.te-weekdays {
  margin-top: 6px;
}
.te-chip {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 3px 10px;
  font-size: 0.72rem;
  border: 1px solid var(--border-soft);
  border-radius: var(--radius-pill);
  background: var(--bg-card-soft);
  color: var(--text-2);
  cursor: pointer;
}
.te-chip.on {
  background: var(--brand-500);
  border-color: var(--brand-500);
  color: #fff;
  font-weight: 600;
}
.te-wd {
  min-width: 28px;
  justify-content: center;
}
.te-dot {
  width: 7px;
  height: 7px;
  border-radius: 50%;
}
.te-newtag {
  display: inline-flex;
  align-items: center;
  gap: 4px;
}
.te-newtag-input {
  width: 110px;
}
.te-mini {
  display: inline-flex;
  align-items: center;
  border: 1px solid var(--border-soft);
  border-radius: var(--radius-sm);
  background: var(--bg-card-soft);
  color: var(--text-3);
  cursor: pointer;
  padding: 3px 5px;
}
.te-inline {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 0.75rem;
  color: var(--text-2);
}
.te-row2 {
  display: flex;
  align-items: center;
  gap: 10px;
  margin-bottom: 10px;
  flex-wrap: wrap;
}
.te-row2 > .te-field {
  flex: 1 1 180px;
  margin-bottom: 0;
}
.te-preview {
  margin: 8px 0 0;
  font-size: 0.72rem;
  color: var(--c-blue-ink);
}
.te-error {
  margin: 6px 0 0;
  font-size: 0.72rem;
  color: var(--c-red-ink);
}
.te-foot {
  display: flex;
  align-items: center;
  gap: 8px;
  margin-top: 16px;
}
.te-spacer {
  flex: 1;
}
.te-btn {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 6px 14px;
  font-size: 0.78rem;
  border: 1px solid var(--border-soft);
  border-radius: var(--radius-md);
  background: var(--bg-card-soft);
  color: var(--text-2);
  cursor: pointer;
}
.te-btn:hover {
  color: var(--text-1);
  border-color: var(--border-strong);
}
.te-btn--primary {
  background: var(--brand-500);
  border-color: var(--brand-500);
  color: #fff;
  font-weight: 600;
}
.te-btn--primary:disabled {
  opacity: 0.55;
  cursor: not-allowed;
}
.te-btn--danger {
  color: var(--c-red-ink);
  border-color: var(--c-red-soft);
}

/* ---- 附件区：图片方图 + 引用文件 chip + 失效态（引用提示常驻在 te-att-note）---- */
.te-atts {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  margin-bottom: 8px;
}
.te-att {
  position: relative;
  display: inline-flex;
  align-items: center;
}
.te-att:hover .te-att-del {
  opacity: 1;
}
.te-att-img {
  width: 56px;
  height: 56px;
  object-fit: cover;
  border-radius: var(--radius-md);
  box-shadow: var(--shadow-item);
  cursor: zoom-in;
  display: block;
}
.te-att.stale .te-att-img {
  opacity: 0.35;
  filter: grayscale(1);
}
.te-att-file {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  border: none;
  border-radius: var(--radius-pill);
  padding: 4px 10px;
  font-size: 12px;
  font-weight: 600;
  background: var(--bg-card-soft);
  color: var(--text-2);
  cursor: pointer;
  max-width: 200px;
  font-family: inherit;
}
.te-att-file:hover {
  filter: brightness(0.96);
}
.te-att-name {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.te-att.stale .te-att-file {
  color: var(--text-3);
  text-decoration: line-through;
}
.te-att-del {
  position: absolute;
  top: -6px;
  right: -6px;
  width: 18px;
  height: 18px;
  border: none;
  border-radius: 50%;
  background: var(--bg-card-solid);
  color: var(--text-3);
  display: flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  opacity: 0;
  box-shadow: var(--shadow-item);
  transition: opacity 0.15s;
}
.te-att-del:hover {
  color: var(--c-red-ink);
}
.te-att-note {
  display: block;
  margin-top: 6px;
  font-size: 11px;
  color: var(--text-3);
  font-style: normal;
}


/* 暂存附件的文件 chip 不可点（保存后才成为真引用）：去按钮态 */
.te-att-file-static {
  cursor: default;
  max-width: 200px;
}



/* ---- 附件图片灯箱（Teleport 到 body，scoped 选择器够不到，用 :global）----
   与 TodoRow 灯箱同一观感：scrim + 模糊、右上角名称条 + 打开原图/关闭 */
:global(.te-lightbox) {
  position: fixed;
  inset: 0;
  z-index: 200;
  background: var(--scrim);
  backdrop-filter: blur(8px);
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 40px;
}
:global(.te-lightbox img) {
  max-width: min(92vw, 1200px);
  max-height: 82vh;
  object-fit: contain;
  border-radius: var(--radius-lg);
  box-shadow: var(--shadow-dock);
}
:global(.te-lightbox .te-lb-bar) {
  position: absolute;
  top: 14px;
  right: 14px;
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 4px;
  border-radius: var(--radius-md);
  background: var(--bg-card-solid);
  box-shadow: var(--shadow-dock);
}
:global(.te-lightbox .te-lb-name) {
  max-width: 280px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-size: 12px;
  color: var(--text-2);
  padding: 0 4px;
}
:global(.te-lightbox .te-lb-btn) {
  width: 26px;
  height: 26px;
  border: none;
  border-radius: 6px;
  background: transparent;
  color: var(--text-2);
  display: flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
}
:global(.te-lightbox .te-lb-btn:hover) {
  background: var(--bg-card-soft);
  color: var(--text-1);
}
</style>
