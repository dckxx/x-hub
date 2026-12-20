<script setup lang="ts">
import { computed, inject, nextTick, onBeforeUnmount, ref, shallowRef, watch, type ComputedRef, type ComponentPublicInstance, type Ref } from 'vue'
import {
  AlertTriangle,
  AlignLeft,
  Bell,
  CalendarDays,
  Check,
  ChevronDown,
  ChevronRight,
  ExternalLink,
  Paperclip,
  Plus,
  Repeat,
  Pin,
  Sun,
  Trash2,
  X,
} from '@lucide/vue'
import { convertFileSrc } from '@tauri-apps/api/core'
import { useStore } from '../stores/workbench'
import { tauriApi } from '../api/tauri'
import type { Todo, TodoAttachment } from '../api/tauri'
import {
  compareChildOrder,
  dueBadge,
  doneAtLabel,
  fmtHM,
  nextRepeatLabel,
  repeatEndLabel,
  repeatLabel,
} from '../utils/todoSchedule'
import { resolveChildDrop, useTodoSubDrag } from '../composables/useTodoSubDrag'
import ConfirmDialog from './ConfirmDialog.vue'
import ContextMenu, { type ContextMenuItem } from './ContextMenu.vue'

/**
 * 待办行（TodoCard 的递归子组件）：父条目与子待办共用一套行渲染。
 * 子待办嵌在父行 .todo-mid 内缩进展示，规则与 docs/prototypes/todo-schedule-prototype.html 一致：
 * 排期徽标（逾期红/今天橙/明天品牌色/其他灰）点击弹出排期层（由卡片提供）；
 * 删除经卡片统一处理（父条目级联删子 + 撤销）。
 */
const props = withDefaults(
  defineProps<{
    todo: Todo
    /** 子待办行：小号勾选、无优先级圆点、无「+」按钮 */
    isSub?: boolean
    highlightId?: number | null
    /** 拖拽中的子待办行（由宿主父行传入；多根组件无法继承 class，走 prop） */
    dragging?: boolean
  }>(),
  { isSub: false, highlightId: null, dragging: false },
)

const emit = defineEmits<{ subdrag: [e: PointerEvent] }>()

const store = useStore()
/** 轻提示（卡片层提供；浮窗等宿主没有时为 noop） */
const showToast = inject<(msg: string, action?: { label: string; onClick: () => void }) => void>(
  'showToast',
  () => {},
)
/** 宿主层单实例确认弹窗（TodoCard 提供）；浮窗等宿主没有时回退到本行自带的那一个 */
const requestRowConfirm = inject<
  ((t: Todo, kids: number, onConfirm: () => void) => void) | null
>('todoRowConfirm', null)
/** 排期弹层（卡片层提供）：浮窗等宿主没有弹层时为 null，日期徽标转只读展示、隐藏「日期」按钮 */
const openSchedule = inject<((t: Todo, el: HTMLElement) => void) | null>('todoOpenSchedule', null)
const canSchedule = openSchedule != null
const removeTodo = inject<(t: Todo) => void>('todoRemoveTodo', () => {})
/** 卡片层统一构建的 父id → 子待办 列表（创建时间倒序），避免每行各自过滤 */
const childrenMap = inject<ComputedRef<Map<number, Todo[]>>>(
  'todoChildren',
  computed(() => new Map()),
)
/** 组内上下拖动：仅顶级行上报给卡片层（子待办不支持拖动），由卡片决定落点与持久化 */
const dragStart = inject<(t: Todo, e: PointerEvent) => void>('todoDragStart', () => {})
const dragId = inject<Ref<number | null>>('todoDragId', ref(null))
/** 当前视图（卡片提供）：子待办拖拽仅待办视图开放，同顶级行 */
const view = inject<Ref<'pending' | 'done'>>('todoView', ref('pending'))

// ---- 四象限圆点（v0.9.14，priority 退役）：点即象限，颜色与四象限视图一一对应 ----
// 用基础 vivid 色而非 soft 淡色（2026-11-29 反馈：壁纸透底下四个 soft 淡色糊成一个颜色），
// 四相 hue 拉满：红 / 蓝 / 橙 / 灰，亮暗主题通用且透明玻璃上仍可辨
const QUADRANT_LABELS = ['重要 · 紧急', '重要 · 不紧急', '不重要 · 紧急', '不重要 · 不紧急'] as const
const QUADRANT_BG = ['var(--c-red)', 'var(--c-blue)', 'var(--c-orange)', 'var(--c-gray)'] as const

// 子待办（仅一层）
const kids = computed(() => childrenMap.value.get(props.todo.id) ?? [])
const doneKids = computed(() => kids.value.filter((k) => k.done).length)

// ---- 子待办折叠/展开：默认展开；行内瞬态状态，不持久化（切走再回来仍展开） ----
const collapsed = ref(false)

function toggleCollapse() {
  collapsed.value = !collapsed.value
}

const badge = computed(() => (props.todo.done ? null : dueBadge(props.todo, new Date())))
/** 已完成行的完成时间徽标（勾选时后端写入 completed_at；null = 旧数据缺失，行内不显示） */
const doneAt = computed(() => (props.todo.done ? doneAtLabel(props.todo.completed_at, new Date()) : null))
/** 周期待办：规则文案 + 结束条件（空串 = 一次性待办） */
const repeatText = computed(() => (props.todo.repeat_mode === 'once' ? '' : repeatLabel(props.todo)))
const repeatTitle = computed(() => {
  if (props.todo.repeat_mode === 'once') return ''
  const end = repeatEndLabel(props.todo)
  const base = `${repeatLabel(props.todo)}${end ? ` · ${end}` : ''}`
  return `${base} · 已累计完成 ${props.todo.repeat_done_count} 次（勾选=完成本轮，日期滚到下一轮）`
})
/** 该条待办的标签（待办专属定义，与笔记标签无关） */
const tagChips = computed(() => {
  const ids = store.todoTagIds(props.todo.id)
  if (!ids.length) return []
  return store.state.todoTags.filter((t) => ids.includes(t.id))
})
const remindOn = computed(() => !props.todo.done && props.todo.remind_at != null)

// ---- 附件行内轻量展示（B-5 口径）：图片缩略前 3 张 + "+n"，文件回形针 chip 前 2 个 + "+n" ----
const atts = computed(() => store.state.todoAttachments[props.todo.id] ?? [])
const attImages = computed(() => atts.value.filter((a) => a.kind === 'image' && a.exists))
const attFiles = computed(() => atts.value.filter((a) => a.kind === 'file'))
const attImgUrl = (a: TodoAttachment) => convertFileSrc(a.abs_path)
const fileChipTitle = (a: TodoAttachment) =>
  a.exists
    ? `打开文件：${a.file_name}（引用原路径，不复制副本）`
    : `原始路径不存在，可能已被移动或删除：${a.src_path}`

/** 图片灯箱（Teleport 到 body；与笔记编辑器灯箱同一交互口径：Esc / 点遮罩 / 关闭钮） */
const lightboxAtt = ref<TodoAttachment | null>(null)
function openLightbox(a: TodoAttachment) {
  lightboxAtt.value = a
}
function closeLightbox() {
  lightboxAtt.value = null
}
function onLightboxKeydown(e: KeyboardEvent) {
  if (e.key === 'Escape') closeLightbox()
}
watch(lightboxAtt, (v) => {
  if (v) window.addEventListener('keydown', onLightboxKeydown)
  else window.removeEventListener('keydown', onLightboxKeydown)
})
// 行卸载时兜底摘掉 window 监听（灯箱开着时该行被删除/撤销的场景）
onBeforeUnmount(() => window.removeEventListener('keydown', onLightboxKeydown))
async function openAttachment(a: TodoAttachment) {
  try {
    await tauriApi.openTodoAttachment(a.id)
  } catch (err) {
    showToast(`打开失败：${typeof err === 'string' ? err : String(err)}`)
  }
}

// ---- 提醒通知方式快捷切换（徽标点击弹菜单；编辑弹层里也能设，同一份 remind_notify_mode）----
const NOTIFY_MODE_ITEMS: { value: string; label: string }[] = [
  { value: 'both', label: '弹窗 + 声音' },
  { value: 'popup', label: '仅弹窗（默认）' },
  { value: 'sound', label: '仅声音' },
  { value: 'none', label: '静默' },
]
const notifyMode = computed(() => {
  const v = props.todo.remind_notify_mode
  return v === 'both' || v === 'sound' || v === 'none' ? v : 'popup'
})
/** 徽标上的模式后缀：默认（popup）不显示，保持历史样式 */
const notifyModeSuffix = computed(
  () => ({ both: ' · 弹窗+声音', sound: ' · 仅声音', none: ' · 静默', popup: '' })[notifyMode.value],
)
const notifyMenu = ref<{ x: number; y: number } | null>(null)
const notifyMenuItems = computed<ContextMenuItem[]>(() =>
  NOTIFY_MODE_ITEMS.map((m) => ({
    label: m.value === notifyMode.value ? `✓ ${m.label}` : m.label,
    onClick: () => void pickNotifyMode(m.value),
  })),
)
function openNotifyMenu(e: MouseEvent) {
  notifyMenu.value = { x: e.clientX, y: e.clientY }
}
async function pickNotifyMode(mode: string) {
  notifyMenu.value = null
  try {
    await store.setTodoNotifyMode(props.todo.id, mode)
  } catch (e) {
    showToast(`设置失败：${typeof e === 'string' ? e : String(e)}`)
  }
}
const showProgress = computed(() => !props.isSub && !props.todo.done && kids.value.length > 0)

function onBadgeClick(e: MouseEvent) {
  if (!canSchedule) return
  const el = e.currentTarget
  if (el instanceof HTMLElement) openSchedule(props.todo, el)
}

/** 点击图钉立即取消置顶（置顶与日期无关，取消后回到按日期分组的位置） */
function unpin() {
  void store
    .setTodoPinned(props.todo.id, false)
    .then(() => showToast(`「${props.todo.title}」已取消置顶`))
    .catch(() => showToast('取消置顶失败，请重试'))
}

function onRowPointerDown(e: PointerEvent) {
  const target = e.target as HTMLElement | null
  // 子待办行嵌在父行 DOM 内，按下会冒泡到父行监听——
  // 只响应最近 .todo-row 恰为当前行的按下，避免拖子待办误拖起父待办
  if (target && target.closest('.todo-row') !== e.currentTarget) return
  if (props.isSub) {
    // 子待办行：上报给宿主父行（kids 列表与容器都在父行实例上）做组内拖拽
    emit('subdrag', e)
    return
  }
  dragStart(props.todo, e)
}

/** 提交中标记：快速双击会让同一条连续翻转两次（视觉上「勾了又弹回」） */
const busy = ref(false)

async function toggle() {
  const wasDone = props.todo.done
  // 勾父带子：父待办标记完成时，未完成的子待办一并勾上（取消完成不连带走子待办，保留各自进度）。
  // 有未完成子项时先确认——静默连勾用户看不见，容易误以为只勾了父条目。
  if (!wasDone && kids.value.some((k) => !k.done)) {
    const n = kids.value.filter((k) => !k.done).length
    if (requestRowConfirm) {
      // 宿主（卡片/视图）有单实例弹窗就用它，本行不再各挂一个
      requestRowConfirm(props.todo, n, () => void applyToggle())
      return
    }
    confirmKids.value = n
    showKidsConfirm.value = true
    return
  }
  await applyToggle()
}

async function applyToggle() {
  if (busy.value) return
  busy.value = true
  try {
    const wasDone = props.todo.done
    // 周期待办：勾选 = 「完成本轮」，日期滚到下一轮（不置 done、不进已完成列表）。
    // 就地滚动后给一条可撤销提示，否则用户会以为点了没反应。
    if (!wasDone && props.todo.repeat_mode !== 'once') {
      const updated = await store.completeTodoRecurring(props.todo.id)
      if (updated) {
        const next = updated.repeat_mode === 'once' ? '周期已结束' : `已滚到 ${nextRepeatLabel(updated, new Date())}`
        showToast(next, {
          label: '撤销',
          onClick: () => void store.undoTodoRecurring(props.todo.id),
        })
      }
      return
    }
    await store.toggleTodo(props.todo.id)
    if (wasDone) return
    for (const k of kids.value) {
      if (!k.done) await store.toggleTodo(k.id)
    }
  } catch {
    showToast('待办状态没能保存，请重试')
  } finally {
    busy.value = false
  }
}

/** 确认弹窗状态：未完成子待办数量（> 0 时弹窗） */
const showKidsConfirm = ref(false)
const confirmKids = ref(0)

async function onKidsConfirm() {
  showKidsConfirm.value = false
  await applyToggle()
}

function onKidsCancel() {
  showKidsConfirm.value = false
}

/** 圆点点击：在四个象限之间循环（1→2→3→4→1），与四象限视图同一写入口 */
async function cycleQuadrant() {
  await store.setTodoQuadrant(props.todo.id, (props.todo.quadrant % 4) + 1)
}

// ---- 子待办拖拽排序 / 跨父改挂 / 升回顶级 ----
// 指针实现原因同卡片层顶级行拖拽：Tauri 主窗口原生拖放拦截与 HTML5 DnD 互斥。
// 子行 pointerdown 经 subdrag 事件上报到宿主父行：移动超阈值才激活。
// 落点不再限于本父行——命中任意顶级行落到它的子列表（resolveChildDrop，
// 与一级拖拽改挂共用同一份命中/几何逻辑）；未命中行且指针在列表容器内
// = 升为顶级落点。仅「未完成」视图开放（同顶级行）。
const { subDragId, dropTargetParentId, dropLineClientY, dropLineLeft, dropLineWidth, promoteActive } =
  useTodoSubDrag()
/** 本行是否为当前拖拽源（只有源行绘制那唯一一条插入线） */
const ownsSubDrag = ref(false)
/** 本行是否为「一级拖拽改挂」的源行：改挂落点的插入线也由源行绘制（共享 useTodoSubDrag 状态） */
const isTopDragSource = computed(() => !props.isSub && dragId.value === props.todo.id)

const isSubDropTarget = computed(
  () => !props.isSub && subDragId.value != null && dropTargetParentId.value === props.todo.id,
)

/** 目标父 id → 其子待办（按 compareChildOrder，与 childrenMap 同口径） */
function kidsOfParent(parentId: number): Todo[] {
  return store.state.todos.filter((t) => t.parent_id === parentId).sort(compareChildOrder)
}

let subDragState: {
  id: number
  /** 拖拽项当前所属父（区分同父重排 vs 跨父改挂 vs 升为顶级的撤销） */
  sourceParentId: number
  /** 拖拽项标题（升为顶级的撤销 toast 用，落库期间行可能已移位） */
  title: string
  /** 插入下标（相对目标父下含被拖项的可见数组）；null = 未命中有效落点 */
  insert: number | null
  targetParentId: number | null
  /** 升为顶级落点激活（未命中行且指针在列表容器内） */
  promote: boolean
  /** 列表滚动容器（升为顶级落点的判定与线宽基准），拖拽开始时从源行向上找 */
  scope: HTMLElement | null
} | null = null

function onSubDragStart(k: Todo, e: PointerEvent) {
  // view=pending 在待办视图默认混合态下也成立（未完成 + 已完成同屏）：已完成的子项
  // 不是可拖拽项，补一道 k.done 拦截，避免把已完成行拖进未完成排序里
  if (e.button !== 0 || view.value !== 'pending' || k.done || props.todo.done) return
  const target = e.target as HTMLElement | null
  // 勾选/删除等交互控件上按下不启动拖拽
  if (target?.closest('button, textarea, input, a, [data-no-drag]')) return
  const el = e.currentTarget as HTMLElement
  const startX = e.clientX
  const startY = e.clientY
  let active = false
  let dead = false
  el.addEventListener('pointermove', onMove)
  el.addEventListener('pointerup', onUp)
  el.addEventListener('pointercancel', onUp)
  // window 兜底：激活前未捕获指针，快速甩动时 up 不落在行上也能清理
  window.addEventListener('pointerup', onUp)
  window.addEventListener('pointercancel', onUp)

  function begin(): boolean {
    // 捕获指针：拖出窗口松开也能收到 pointerup，不会悬挂在拖拽态
    try {
      el.setPointerCapture(e.pointerId)
    } catch {
      /* 指针已释放时忽略，window 监听兜底场景极少 */
    }
    subDragState = {
      id: k.id,
      sourceParentId: props.todo.id,
      title: k.title,
      insert: null,
      targetParentId: null,
      promote: false,
      scope: el.closest<HTMLElement>('[data-todo-list]'),
    }
    subDragId.value = k.id
    dropTargetParentId.value = props.todo.id
    ownsSubDrag.value = true
    promoteActive.value = false
    document.body.classList.add('todo-row-dragging')
    document.getSelection()?.removeAllRanges()
    return true
  }

  function onMove(ev: PointerEvent) {
    if (dead) return
    if (!active) {
      if (Math.hypot(ev.clientX - startX, ev.clientY - startY) < 5) return
      if (!begin()) {
        dead = true
        return
      }
      active = true
    }
    updateSubDragLine(ev.clientX, ev.clientY)
  }

  function onUp() {
    el.removeEventListener('pointermove', onMove)
    el.removeEventListener('pointerup', onUp)
    el.removeEventListener('pointercancel', onUp)
    window.removeEventListener('pointerup', onUp)
    window.removeEventListener('pointercancel', onUp)
    // 捕获成功时同一 pointerup 可能到两次（el 目标阶段 + window 冒泡）；
    // 归零 active 保证 finishSubDrag 只执行一次
    if (!active) return
    active = false
    finishSubDrag()
  }
}

/**
 * 指针位置 → 落点：命中顶级行 = 改挂/重排落点（resolveChildDrop 与一级拖拽共用）；
 * 未命中任何行且指针在列表容器内 = 升为顶级落点（虚线 + 提示随指针）。
 * 落点信息（视口坐标）写进共享态。
 */
function updateSubDragLine(clientX: number, clientY: number) {
  const ds = subDragState
  if (!ds) return
  const hit = resolveChildDrop(clientX, clientY, (pid) => kidsOfParent(pid).length)
  if (hit) {
    ds.insert = hit.insert
    ds.targetParentId = hit.parentId
    ds.promote = false
    dropTargetParentId.value = hit.parentId
    dropLineClientY.value = hit.edgeY
    dropLineLeft.value = hit.left
    dropLineWidth.value = hit.width
    promoteActive.value = false
    return
  }
  // 未命中行：指针在列表容器内（含容器本体）→ 升为顶级落点；容器外无落点
  const under = document.elementFromPoint(clientX, clientY) as HTMLElement | null
  const scope = ds.scope
  const inScope = scope != null && under != null && (under === scope || scope.contains(under))
  if (inScope && scope) {
    // 列表空白处：松手 = 升为顶级（parent_id / sort_order 双清，回到分组默认排序）
    const rect = scope.getBoundingClientRect()
    ds.insert = null
    ds.targetParentId = null
    ds.promote = true
    dropTargetParentId.value = null
    dropLineClientY.value = clientY
    dropLineLeft.value = rect.left + 8
    dropLineWidth.value = Math.max(rect.width - 16, 40)
    promoteActive.value = true
    return
  }
  ds.insert = null
  ds.targetParentId = null
  ds.promote = false
  dropTargetParentId.value = null
  dropLineClientY.value = null
  promoteActive.value = false
}

/** 松开落点：同父 = 重排；跨父 = 改挂（写 parent_id + 目标父下整列 sort_order）；列表空白 = 升为顶级 */
function finishSubDrag() {
  const ds = subDragState
  document.body.classList.remove('todo-row-dragging')
  subDragId.value = null
  dropTargetParentId.value = null
  dropLineClientY.value = null
  promoteActive.value = false
  ownsSubDrag.value = false
  subDragState = null
  if (!ds) return
  if (ds.promote) {
    const sub = { id: ds.id, title: ds.title, oldParentId: ds.sourceParentId }
    void store
      .detachTodoChild(sub.id)
      .then(() => {
        showToast(`「${sub.title}」已升为顶级待办`, {
          label: '撤销',
          onClick: () => {
            // 撤销 = 挂回原子父（追加到末尾，与新建子待办同落位）
            const ids = kidsOfParent(sub.oldParentId).map((x) => x.id)
            ids.push(sub.id)
            void store
              .moveTodoChild(sub.id, sub.oldParentId, ids)
              .catch(() => showToast('恢复失败，请重试'))
          },
        })
      })
      .catch(() => showToast('升为顶级失败，请重试'))
    return
  }
  if (ds.insert == null || ds.targetParentId == null) return
  const targetKids = kidsOfParent(ds.targetParentId)
  if (ds.targetParentId === ds.sourceParentId) {
    // 同父：插入下标相对「含被拖项」的数组，先移除再插入需换算
    const ids = targetKids.map((x) => x.id)
    const from = ids.indexOf(ds.id)
    if (from < 0) return
    const final = ds.insert > from ? ds.insert - 1 : ds.insert
    if (final === from) return
    const without = ids.filter((_, i) => i !== from)
    without.splice(final, 0, ds.id)
    void store.reorderTodos(without)
  } else {
    const ids = targetKids.map((x) => x.id)
    ids.splice(Math.min(ds.insert, ids.length), 0, ds.id)
    void store.moveTodoChild(ds.id, ds.targetParentId, ids).catch(() => showToast('移动失败，请重试'))
  }
}

// ---- 行内编辑（双击内容，600ms 自动保存体系外的显式提交） ----
const editing = ref(false)
const editText = ref('')
const editInputRef = ref<HTMLTextAreaElement | null>(null)
function setEditInput(el: Element | ComponentPublicInstance | null) {
  editInputRef.value = el instanceof HTMLTextAreaElement ? el : null
}

function startEdit() {
  editing.value = true
  editText.value = props.todo.title
  nextTick(() => {
    const el = editInputRef.value
    if (!el) return
    el.style.height = 'auto'
    el.style.height = `${el.scrollHeight}px`
    el.focus()
  })
}

function autoResizeEdit(e: Event) {
  const el = e.target as HTMLTextAreaElement
  el.style.height = 'auto'
  el.style.height = `${el.scrollHeight}px`
}

function commitEdit() {
  if (!editing.value) return
  editing.value = false
  const title = editText.value.trim()
  if (!title || title === props.todo.title) return
  void store.updateTodo(props.todo.id, title)
}

/** 回车保存（Shift+回车换行，组合键不拦截）；Esc 取消见模板 */
function onEditKeydown(e: KeyboardEvent) {
  if (e.isComposing) return
  if (e.shiftKey || e.ctrlKey || e.metaKey || e.altKey) return
  e.preventDefault()
  commitEdit()
}

// ---- 添加子待办 ----
const addingSub = ref(false)
const subText = ref('')
const subInputRef = ref<HTMLInputElement | null>(null)
function setSubInput(el: Element | ComponentPublicInstance | null) {
  subInputRef.value = el instanceof HTMLInputElement ? el : null
}

function toggleSubAdd() {
  addingSub.value = !addingSub.value
  subText.value = ''
  if (addingSub.value) {
    // 折叠中点「+」先展开，保证输入行与既有子待办一起可见
    collapsed.value = false
    nextTick(() => {
      const el = subInputRef.value
      el?.focus()
      el?.scrollIntoView({ block: 'nearest' })
    })
  }
}

/**
 * 提交子待办。keepOpen = 回车连录：提交后输入框留在原地（清空 + 聚焦）等待下一条，
 * 空回车 = 结束录入收起输入框；失焦路径（onSubBlur）不带 keepOpen，提交后照旧收起。
 */
function commitSub(keepOpen = false) {
  const title = subText.value.trim()
  if (title) void store.createTodo(title, props.todo.id)
  subText.value = ''
  if (!keepOpen || !title) {
    addingSub.value = false
    return
  }
  nextTick(() => {
    const el = subInputRef.value
    el?.focus()
    el?.scrollIntoView({ block: 'nearest' })
  })
}

function onSubKeydown(e: KeyboardEvent) {
  if (e.isComposing) return
  if (e.key === 'Enter') commitSub(true)
}

/** 失焦即提交（有内容）或收起（空），点取消按钮用 mousedown.prevent 跳过 blur */
function onSubBlur() {
  if (!addingSub.value) return
  const title = subText.value.trim()
  if (title) commitSub()
  else addingSub.value = false
}

// ---- 悬浮卡片：标题被截断时补全文案 + 展示描述（Markdown 渲染） ----
// 描述在 0.6.5 只有编辑弹层能写、列表里没有任何展示位（用户写了看不到），
// 这里用「鼠标挪到行上悬浮展示」补齐：不占行高，也不打断列表排布。
const tip = ref<{ visible: boolean; title: string; x: number; y: number }>({
  visible: false,
  title: '',
  x: 0,
  y: 0,
})

// marked + DOMPurify 按需加载：浮窗是独立窗口（只用到 TodoRow），
// 静态引入会把这两个库塞进浮窗首屏包；首次悬浮时才拉，之后常驻。
const md = shallowRef<typeof import('../utils/markdownHtml') | null>(null)
let mdLoading = false
function ensureMd() {
  if (md.value || mdLoading) return
  mdLoading = true
  void import('../utils/markdownHtml').then((m) => {
    md.value = m
  })
}
const descHtml = computed(() => (md.value ? md.value.renderMarkdown(props.todo.description) : ''))

function onRowEnter(e: MouseEvent) {
  const row = e.currentTarget as HTMLElement | null
  if (!row) return
  const label = row.querySelector<HTMLElement>('.todo-label')
  // 标题被 5 行截断时才有必要补全文案（否则与行内文字重复）
  const clamped = label != null && label.scrollHeight > label.clientHeight + 2
  const hasDesc = props.todo.description.trim() !== ''
  if (!clamped && !hasDesc) return
  if (hasDesc) ensureMd()
  const rect = row.getBoundingClientRect()
  tip.value = {
    visible: true,
    title: clamped ? props.todo.title : '',
    x: rect.left,
    y: rect.bottom + 6,
  }
}

function hideTip() {
  tip.value.visible = false
}
</script>

<template>
  <div
    class="todo-row"
    :class="{ done: todo.done, sub: isSub, highlight: todo.id === highlightId, dragging: todo.id === dragId || dragging, 'sub-drop-target': isSubDropTarget }"
    :data-todo-id="todo.id"
    @pointerdown="onRowPointerDown"
    @mouseenter="onRowEnter"
    @mouseleave="hideTip"
  >
    <button
      class="todo-check"
      :class="{ checked: todo.done, sub: isSub }"
      type="button"
      :disabled="busy"
      :title="todo.done ? '取消完成' : '标记完成'"
      :aria-label="todo.done ? '取消完成' : '标记完成'"
      @click="toggle"
    >
      <Check v-if="todo.done" :size="isSub ? 9 : 11" :stroke-width="3" />
    </button>

    <button
      v-if="!isSub"
      class="todo-priority"
      type="button"
      :style="{ background: QUADRANT_BG[todo.quadrant - 1] }"
      :title="'象限：' + QUADRANT_LABELS[todo.quadrant - 1] + '，点击切换'"
      :aria-label="'象限：' + QUADRANT_LABELS[todo.quadrant - 1] + '，点击切换'"
      @click="cycleQuadrant"
    ></button>

    <div class="todo-mid">
      <textarea
        v-if="editing"
        :ref="setEditInput"
        v-model="editText"
        class="todo-edit"
        rows="1"
        :aria-label="'编辑待办：' + todo.title"
        @input="autoResizeEdit"
        @keydown.enter="onEditKeydown"
        @keydown.esc="editing = false"
        @blur="commitEdit"
      ></textarea>
      <div v-else class="todo-line">
        <!-- 图钉绝对定位在首行「第一个字」前面（只缩进首行），不参与换行后的行首缩进 -->
        <span class="todo-mainline" :class="{ 'has-pin': todo.pinned }">
          <button
            v-if="todo.pinned"
            class="todo-pin"
            type="button"
            aria-label="取消置顶"
            title="已置顶（与日期无关，固定在「置顶」区），点击取消"
            @click.stop="unpin"
          >
            <Pin :size="12" :stroke-width="2.2" />
          </button>
          <span
            class="todo-label"
            @dblclick="startEdit"
          >{{ todo.title }}</span>
        </span>
        <!-- 有补充说明的行给一个小标记：否则「写了描述」在列表里完全看不出来 -->
        <span
          v-if="todo.description.trim()"
          class="todo-desc-mark"
          title="有补充说明（鼠标移到这一行查看）"
          aria-hidden="true"
        >
          <AlignLeft :size="10" :stroke-width="2.2" />
        </span>

        <!-- 徽标与标题同一 flex 行：短标题尾随同行，长标题放不下自动换行兜底 -->
        <div v-if="!todo.done" class="todo-badges">
          <button
            v-if="badge"
            class="todo-badge"
            :class="[badge.kind, { static: !canSchedule }]"
            type="button"
            :title="canSchedule ? '点击设置截止/提醒' : undefined"
            @click="onBadgeClick"
          >
            <AlertTriangle v-if="badge.kind === 'over'" :size="10" :stroke-width="2" />
            <Sun v-else-if="badge.kind === 'today'" :size="10" :stroke-width="2" />
            <CalendarDays v-else :size="10" :stroke-width="2" />
            {{ badge.text }}
          </button>
          <button
            v-if="remindOn && todo.remind_at != null"
            class="todo-badge remind"
            type="button"
            title="点击切换提醒通知方式（弹窗/声音）"
            @click.stop="openNotifyMenu"
          >
            <Bell :size="10" :stroke-width="2" />
            提醒 {{ fmtHM(todo.remind_at) }}{{ notifyModeSuffix }}
          </button>
          <span v-if="repeatText" class="todo-badge repeat" :title="repeatTitle">
            <Repeat :size="10" :stroke-width="2" />
            {{ repeatText }}
          </span>
          <span v-if="tagChips.length" class="todo-tags">
            <span v-for="tag in tagChips" :key="tag.id" class="todo-tag" :title="tag.name">
              <i class="dot" :style="{ background: tag.color || 'var(--brand-500)' }"></i>{{ tag.name }}
            </span>
          </span>
          <!-- 附件行内轻量展示：图片缩略前 3 + "+n"（点击灯箱），文件 chip 前 2 + "+n"（点击系统打开；
               失效灰态仍保留路径文本可手动找回）。只在徽标行里占位，弹窗内才有完整的增删入口 -->
          <span v-if="attImages.length || attFiles.length" class="att-row">
            <button
              v-for="a in attImages.slice(0, 3)"
              :key="a.id"
              class="att-thumb"
              type="button"
              :title="'查看图片：' + a.file_name"
              @click.stop="openLightbox(a)"
            >
              <img :src="attImgUrl(a)" :alt="a.file_name" draggable="false" loading="lazy" />
            </button>
            <span v-if="attImages.length > 3" class="att-more">+{{ attImages.length - 3 }}</span>
            <button
              v-for="a in attFiles.slice(0, 2)"
              :key="a.id"
              class="att-file"
              :class="{ stale: !a.exists }"
              type="button"
              :title="fileChipTitle(a)"
              @click.stop="openAttachment(a)"
            >
              <Paperclip :size="10" :stroke-width="2" />{{ a.file_name }}
            </button>
            <span v-if="attFiles.length > 2" class="att-more">+{{ attFiles.length - 2 }}</span>
          </span>
          <span
            v-if="showProgress"
            class="sub-progress"
            :title="`${doneKids}/${kids.length} 个子待办已完成`"
          >
            <span class="bar"><i :style="{ width: (doneKids / kids.length) * 100 + '%' }"></i></span>
            <span class="cnt">{{ doneKids }}/{{ kids.length }}</span>
          </span>
        </div>

        <!-- 已完成行：完成时间徽标挂在行尾（margin-left:auto 靠右；hover 操作条浮盖其上，不挤动布局） -->
        <span
          v-if="doneAt"
          class="todo-done-at"
          :title="`完成于 ${doneAt.full}`"
        >
          <Check :size="10" :stroke-width="2.4" />
          {{ doneAt.text }}
        </span>

        <!-- 悬浮操作条：绝对定位在标题行右上（不参与换行），显隐只切 opacity——
             按钮此前 display:none→flex 在文档流里参与换行，hover 时把徽标/标题挤换行、
             行高变化又反过来改变 hover 命中，数据多时鼠标滑过整列连续跳动 -->
        <div class="todo-actions" :class="{ collapsed }">
          <!-- 折叠/展开子待办：默认展开；折叠态整条常驻可见，否则找不到展开入口 -->
          <button
            v-if="!isSub && kids.length"
            class="todo-collapser"
            type="button"
            :title="collapsed ? '展开子待办' : '折叠子待办'"
            :aria-label="collapsed ? '展开子待办' : '折叠子待办'"
            :aria-expanded="!collapsed"
            @click="toggleCollapse"
          >
            <ChevronRight v-if="collapsed" :size="12" :stroke-width="2.2" />
            <ChevronDown v-else :size="12" :stroke-width="2.2" />
          </button>
          <button
            v-if="!todo.done && !badge && canSchedule"
            class="todo-badge-add"
            type="button"
            title="设置截止日期/提醒"
            @click="onBadgeClick"
          >
            <CalendarDays :size="10" :stroke-width="2" />
            <span>日期</span>
          </button>
          <button
            v-if="!isSub"
            class="todo-subadd"
            type="button"
            :title="addingSub ? '收起' : '添加子待办'"
            :aria-label="addingSub ? '收起子待办输入' : '添加子待办'"
            @mousedown.prevent
            @click="toggleSubAdd"
          >
            <X v-if="addingSub" :size="12" :stroke-width="2.4" />
            <Plus v-else :size="12" :stroke-width="2.4" />
          </button>
          <button
            class="todo-del"
            type="button"
            :title="isSub ? '删除子待办' : kids.length ? '删除（级联删除子待办）' : '删除'"
            :aria-label="isSub ? '删除子待办' : kids.length ? '删除（级联删除子待办）' : '删除'"
            @click="removeTodo(todo)"
          >
            <Trash2 :size="12" :stroke-width="2" />
          </button>
        </div>
      </div>

      <!-- 折叠时隐藏子待办列表；addingSub 打开时输入行必须可见（toggleSubAdd 已先展开，此处兜底）；
           子待办拖拽悬停到本行时临时展开（空 / 折叠父行也要给出放置区） -->
      <div
        v-if="(kids.length && !collapsed) || addingSub || isSubDropTarget"
        class="todo-subs"
      >
        <TodoRow
          v-for="k in kids"
          :key="k.id"
          :todo="k"
          is-sub
          :highlight-id="highlightId"
          :dragging="k.id === subDragId"
          @subdrag="onSubDragStart(k, $event)"
        />
        <div v-if="addingSub" class="todo-sub-input-row">
          <span class="sub-dot" aria-hidden="true"></span>
          <input
            :ref="setSubInput"
            v-model="subText"
            class="todo-sub-input"
            placeholder="输入子待办，回车确认"
            aria-label="添加子待办"
            @keydown.enter.prevent="onSubKeydown"
            @keydown.esc="addingSub = false"
            @blur="onSubBlur"
          />
          <button
            class="todo-del todo-sub-cancel"
            type="button"
            title="取消"
            aria-label="取消添加子待办"
            @mousedown.prevent
            @click="addingSub = false"
          >
            <X :size="12" :stroke-width="2.4" />
          </button>
        </div>
        <div v-if="isSubDropTarget && kids.length === 0 && !addingSub" class="todo-sub-drop-hint">
          松手放到这里作为子待办
        </div>
      </div>
    </div>

  </div>

  <Teleport to="body">
    <Transition name="tip">
      <div
        v-if="tip.visible"
        class="todo-tip"
        :style="{ left: tip.x + 'px', top: tip.y + 'px' }"
        role="tooltip"
      >
        <div v-if="tip.title" class="todo-tip-title">{{ tip.title }}</div>
        <div v-if="descHtml" class="todo-tip-md" v-html="descHtml"></div>
      </div>
    </Transition>
  </Teleport>

  <!-- 跨父拖拽插入线：只由拖拽源行绘制一条（子待办拖拽源 = ownsSubDrag；
       一级拖拽改挂源 = isTopDragSource，两种源共用 useTodoSubDrag 的落点状态），
       fixed 定位（视口坐标）；升为顶级落点转虚线样式 -->
  <Teleport to="body">
    <div
      v-if="(ownsSubDrag || isTopDragSource) && dropLineClientY != null"
      class="todo-sub-drop-line"
      :class="{ promote: promoteActive }"
      :style="{ left: dropLineLeft + 'px', top: dropLineClientY + 'px', width: dropLineWidth + 'px' }"
      aria-hidden="true"
    ></div>
    <div
      v-if="ownsSubDrag && promoteActive"
      class="todo-sub-promote-tip"
      :style="{ left: dropLineLeft + 'px', top: (dropLineClientY ?? 0) + 8 + 'px' }"
    >
      松手升为顶级待办
    </div>
  </Teleport>

  <ConfirmDialog
    :visible="showKidsConfirm"
    title="还有子待办未完成"
    :message="`「${props.todo.title}」下还有 ${confirmKids} 条子待办未完成，是否确认完成？`"
    hint="确认后会一并勾选这些子待办；取消则本条待办保持未完成。"
    confirm-text="确认并勾选子项"
    @confirm="onKidsConfirm"
    @cancel="onKidsCancel"
  />

  <ContextMenu
    :visible="notifyMenu != null"
    :x="notifyMenu?.x ?? 0"
    :y="notifyMenu?.y ?? 0"
    :items="notifyMenuItems"
    @close="notifyMenu = null"
  />

  <!-- 附件图片灯箱：Teleport 到 body + --scrim 遮罩（与笔记编辑器灯箱同一交互口径） -->
  <Teleport to="body">
    <div
      v-if="lightboxAtt"
      class="todo-att-lightbox"
      @click.self="closeLightbox"
      @keydown.esc="closeLightbox"
    >
      <img :src="attImgUrl(lightboxAtt)" :alt="lightboxAtt.file_name" />
      <div class="lb-bar">
        <span class="lb-name">{{ lightboxAtt.file_name }}</span>
        <button class="lb-btn" type="button" title="打开原图（系统查看器）" @click="openAttachment(lightboxAtt)">
          <ExternalLink :size="13" :stroke-width="2" />
        </button>
        <button class="lb-btn" type="button" title="关闭（Esc）" @click="closeLightbox">
          <X :size="14" :stroke-width="2.2" />
        </button>
      </div>
    </div>
  </Teleport>
</template>

<style scoped>
.todo-row {
  display: flex;
  align-items: flex-start;
  gap: 8px;
  padding: 6px;
  border-radius: var(--radius-sm);
  transition: background 0.3s;
}
.todo-row:hover {
  background: var(--bg-card-soft);
}
.todo-row.highlight {
  background: var(--brand-50);
  transition: background 0.5s;
}
/* 拖拽中的行半透明让位（落点由卡片层/宿主父行的插入线指示） */
.todo-row.dragging {
  opacity: 0.35;
}
/* 拖拽期间全局禁选 + 抓手光标（body 在组件外，用 :global 逃出 scoped）。
   与 TodoCard 重复声明是有意的：待办浮窗窗口不加载卡片样式，这里保证
   浮窗内子待办拖拽也有抓手光标与禁选 */
:global(body.todo-row-dragging) {
  cursor: grabbing;
  user-select: none;
  -webkit-user-select: none;
}
/* 子行嵌在父行 .todo-mid（父待办首字列）内，不再额外缩进，
   让子复选框与父待办第一个字对齐 */
.todo-row.sub {
  padding-left: 0;
}

.todo-check {
  flex-shrink: 0;
  width: 18px;
  height: 18px;
  margin-top: 1px;
  border: 1.5px solid var(--border-strong);
  border-radius: var(--radius-pill);
  background: transparent;
  display: flex;
  align-items: center;
  justify-content: center;
  color: var(--text-on-accent);
  padding: 0;
  cursor: pointer;
  transition: background 0.18s, border-color 0.18s, transform 0.18s;
}
.todo-check:hover {
  border-color: var(--brand-500);
  background: var(--brand-50);
}
.todo-check:active {
  transform: scale(0.9);
}
.todo-check.checked {
  background: var(--brand-500);
  border-color: var(--brand-500);
}
.todo-check.sub {
  width: 15px;
  height: 15px;
  border-width: 1.2px;
}

.todo-priority {
  flex-shrink: 0;
  width: 10px;
  height: 10px;
  margin-top: 5px;
  border: none;
  border-radius: 50%;
  padding: 0;
  cursor: pointer;
  transition: transform 0.18s, filter 0.18s;
  /* 细暗环：vivid 色在亮玻璃/壁纸上仍收住边缘（与四象限 tq-pri 同口径） */
  box-shadow: inset 0 0 0 1px rgb(0 0 0 / 12%);
}
.todo-priority:hover {
  transform: scale(1.35);
  filter: brightness(0.97);
}
.todo-priority:active {
  transform: scale(0.92);
}

.todo-mid {
  flex: 1;
  min-width: 0;
}
/* 标题 + 徽标同一 flex 行：徽标尾随标题末尾，放不下时整组换行到下一行；
   同时是悬浮操作条（.todo-actions）的定位锚点 */
.todo-line {
  position: relative;
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  column-gap: 6px;
  row-gap: 2px;
  min-width: 0;
}
.todo-label {
  display: -webkit-box;
  -webkit-box-orient: vertical;
  -webkit-line-clamp: 5;
  overflow: hidden;
  flex: 0 1 auto;
  min-width: 0;
  font-size: 0.8125em;
  line-height: 1.45;
  color: var(--text-1);
  white-space: pre-wrap;
  word-break: break-word;
  cursor: text;
}
.todo-row.sub .todo-label {
  font-size: 0.75em;
  color: var(--text-2);
}
.todo-row.done .todo-label {
  text-decoration: line-through;
  opacity: 0.6;
  color: var(--text-3);
}
/* 有补充说明的行标记：只做提示，不可点（点击/双击语义留给标题本身） */
.todo-desc-mark {
  display: inline-flex;
  align-items: center;
  flex-shrink: 0;
  color: var(--text-4);
  cursor: default;
}

/* 已完成行的完成时间徽标：与日期徽标同语言的弱化灰 pill，靠右对齐；
   margin-left:auto 把它推到行尾，hover 操作按钮在它左侧出现，不会挤动它 */
.todo-done-at {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  flex-shrink: 0;
  margin-left: auto;
  padding: 1px 8px;
  border-radius: var(--radius-pill);
  background: var(--bg-card-soft);
  color: var(--text-3);
  font-size: 0.625em;
  font-weight: 600;
  line-height: 14px;
  cursor: default;
}

.todo-edit {
  width: 100%;
  border: 1px solid var(--brand-500);
  border-radius: 6px;
  background: var(--bg-card-solid);
  color: var(--text-1);
  font-size: 0.8125em;
  line-height: 1.45;
  font-family: inherit;
  padding: 2px 6px;
  outline: none;
  box-shadow: var(--shadow-focus);
  resize: none;
  overflow-y: auto;
  min-height: 22px;
  max-height: 40vh;
}

/* ---- 徽标行 ---- */
.todo-badges {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}
.todo-badge {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  border: none;
  border-radius: var(--radius-pill);
  padding: 1px 8px;
  font-size: 0.625em;
  font-weight: 600;
  line-height: 14px;
  cursor: pointer;
  transition: filter 0.18s, transform 0.18s;
  font-family: inherit;
}
.todo-badge:hover {
  filter: brightness(0.96);
  transform: translateY(-1px);
}
.todo-badge:active {
  transform: scale(0.96);
}
.todo-badge.over {
  background: var(--c-red-soft);
  color: var(--c-red-ink);
}
.todo-badge.today {
  background: var(--c-orange-soft);
  color: var(--c-orange-ink);
}
.todo-badge.tmr {
  background: var(--brand-50);
  color: var(--brand-500);
}
.todo-badge.date {
  background: var(--bg-card-soft);
  color: var(--text-3);
}
.todo-badge.remind {
  background: var(--c-green-soft);
  color: var(--c-green-ink);
  cursor: default;
}
/* 周期徽标：蓝色（与倒计时/重复语义一致），只读展示 */
.todo-badge.repeat {
  background: var(--c-blue-soft);
  color: var(--c-blue-ink);
  cursor: default;
}
.todo-badge.repeat:hover {
  transform: none;
  filter: none;
}
/* 图钉 + 标题：图钉绝对定位在首行第一个字前面，只有首行缩进（text-indent 只作用于首行） */
.todo-mainline {
  position: relative;
  display: block;
  flex: 0 1 auto;
  min-width: 0;
}
.todo-mainline.has-pin .todo-label {
  text-indent: 17px;
}
/* 置顶图钉：行首标识，颜色与「置顶」分区标题一致 */
.todo-pin {
  position: absolute;
  left: 0;
  top: 3px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  padding: 0;
  border: none;
  background: transparent;
  color: var(--brand-500);
  cursor: pointer;
}
.todo-pin:hover {
  color: var(--c-red-ink);
}
/* 待办标签：小圆点 + 名字 */
.todo-tags {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}
.todo-tag {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  padding: 0 6px;
  border-radius: var(--radius-pill);
  background: var(--bg-card-soft);
  border: 1px solid var(--border-soft);
  color: var(--text-3);
  font-size: 0.625em;
  font-weight: 600;
}
.todo-tag .dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  flex-shrink: 0;
}
.todo-badge.remind:hover {
  transform: none;
  filter: none;
}
/* 无排期弹层的宿主（浮窗）：日期徽标只读展示 */
.todo-badge.static {
  cursor: default;
}
.todo-badge.static:hover {
  transform: none;
  filter: none;
}
.todo-badge-add {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  border: none;
  background: transparent;
  border-radius: var(--radius-pill);
  padding: 1px 6px;
  font-size: 0.625em;
  font-weight: 500;
  color: var(--text-4);
  cursor: pointer;
  line-height: 14px;
  transition: background 0.18s, color 0.18s;
  font-family: inherit;
}
/* 常驻渲染在悬浮操作条内（整条 opacity 控制显隐），不再随 hover 占位渲染——
   那会在标题较长时挤出幻影空行/挤动布局 */
.todo-badge-add:hover {
  background: var(--bg-card-soft);
  color: var(--brand-500);
}

/* ---- 子待办进度 ---- */
.sub-progress {
  display: inline-flex;
  align-items: center;
  gap: 5px;
}
.sub-progress .bar {
  width: 46px;
  height: 4px;
  border-radius: var(--radius-pill);
  background: var(--bg-card-soft);
  overflow: hidden;
}
.sub-progress .bar i {
  display: block;
  height: 100%;
  background: var(--brand-500);
  border-radius: var(--radius-pill);
  transition: width 0.3s;
}
.sub-progress .cnt {
  font-size: 0.625em;
  font-weight: 600;
  color: var(--text-3);
}

/* ---- 子待办区 ---- */
.todo-subs {
  margin-top: 2px;
}
/* 空 / 折叠父行在拖拽悬停时给出的放置区提示 */
.todo-sub-drop-hint {
  margin: 2px 0 2px 0;
  padding: 4px 8px;
  border: 1px dashed var(--brand-500);
  border-radius: var(--radius-sm);
  color: var(--brand-500);
  font-size: 0.6875em;
  line-height: 1.4;
  opacity: 0.9;
  pointer-events: none;
}
/* 跨父拖拽落点父行高亮 */
.todo-row.sub-drop-target {
  background: var(--brand-50);
  box-shadow: inset 0 0 0 1px var(--brand-500);
}
/* 跨父拖拽插入线：fixed 定位于视口，由拖拽源行 Teleport 到 body 绘制 */
.todo-sub-drop-line {
  position: fixed;
  height: 2px;
  border-radius: 1px;
  background: var(--brand-500);
  box-shadow: 0 0 6px var(--brand-glow);
  pointer-events: none;
  z-index: 30;
}
.todo-sub-drop-line::before {
  content: '';
  position: absolute;
  left: -1px;
  top: -2px;
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: var(--brand-500);
}
/* 升为顶级落点：同一根线转虚线（与改挂/重排的实线区分开，松手语义不同） */
.todo-sub-drop-line.promote {
  background: repeating-linear-gradient(90deg, var(--brand-500) 0 7px, transparent 7px 13px);
  box-shadow: none;
}
/* 升为顶级落点的跟随提示：钉在虚线下方，松手前一眼看懂去向 */
.todo-sub-promote-tip {
  position: fixed;
  z-index: 30;
  padding: 2px 8px;
  border-radius: var(--radius-pill);
  background: var(--brand-500);
  color: var(--text-on-accent);
  font-size: 0.625rem;
  font-weight: 600;
  line-height: 16px;
  white-space: nowrap;
  pointer-events: none;
  box-shadow: 0 0 6px var(--brand-glow);
}
.todo-sub-input-row {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 2px 6px 2px 0;
}
.sub-dot {
  width: 15px;
  height: 15px;
  border: 1.2px solid var(--border-strong);
  border-radius: 50%;
  flex-shrink: 0;
  display: inline-block;
}
.todo-sub-input {
  flex: 1;
  min-width: 0;
  border: 1px solid var(--border-soft);
  border-radius: 6px;
  background: var(--input-bg);
  color: var(--text-1);
  font-size: 0.75em;
  line-height: 1.4;
  font-family: inherit;
  padding: 3px 8px;
  outline: none;
  transition: border-color 0.18s, box-shadow 0.18s;
}
.todo-sub-input:focus {
  border-color: var(--brand-500);
  box-shadow: var(--shadow-focus);
}
.todo-sub-input::placeholder {
  color: var(--text-4);
}
/* ---- 悬浮操作条：绝对定位在标题行右上，显隐只切 opacity/pointer-events。
   此前按钮 display:none→flex 参与文档流换行，hover 时把徽标/标题挤换行、行高
   变化又反过来改变 hover 命中——数据多时鼠标滑过整列连续跳动。移出文档流后
   显隐零布局影响；代价是出现时浮盖行尾内容，故给实底小条兜住可读性 */
.todo-actions {
  position: absolute;
  top: -4px;
  right: -6px;
  z-index: 2;
  display: inline-flex;
  align-items: center;
  gap: 2px;
  padding: 1px 3px;
  border-radius: var(--radius-pill);
  background: var(--bg-card-solid);
  border: 1px solid var(--border-soft);
  box-shadow: var(--shadow-item);
  opacity: 0;
  pointer-events: none;
  transition: opacity 0.12s ease-out;
}
.todo-row:hover .todo-actions,
.todo-row:focus-within .todo-actions {
  opacity: 1;
  pointer-events: auto;
}
/* 折叠子待办时常驻显示（不随 hover 隐藏）：重新展开的入口必须随时可见 */
.todo-actions.collapsed {
  opacity: 1;
  pointer-events: auto;
}

/* ---- 操作条内的按钮：常驻渲染，显隐交给容器 opacity ---- */
.todo-collapser,
.todo-subadd,
.todo-del {
  flex-shrink: 0;
  width: 22px;
  height: 22px;
  border: none;
  background: transparent;
  border-radius: var(--radius-sm);
  display: flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  transition: background 0.18s, color 0.18s;
}
.todo-collapser {
  color: var(--text-3);
}
.todo-subadd {
  color: var(--text-4);
}
.todo-del {
  color: var(--text-3);
}
/* 拖拽期间锁定操作条显隐：hover 引发的按钮浮现会干扰落点指示线。
   !important 压过 scoped 下特异性更高的 hover/collapsed 规则（:global 编译后不带 data-v）。
   注意：选择器必须整体包进一个 :global() ——「:global(前缀) 后代」写法会被
   Tailwind4/lightningcss 管线吃掉后代部分，编译成 body 本体（整页消失） */
:global(body.todo-row-dragging .todo-actions) {
  opacity: 0 !important;
  pointer-events: none !important;
}
.todo-collapser:hover {
  background: var(--brand-50);
  color: var(--brand-500);
}
.todo-subadd:hover {
  background: var(--brand-50);
  color: var(--brand-500);
}
.todo-del:hover {
  background: var(--c-red-soft);
  color: var(--c-red-ink);
}

.todo-tip {
  position: fixed;
  z-index: 900;
  max-width: 340px;
  padding: 8px 12px;
  border-radius: var(--radius-md);
  background: var(--bg-card-solid);
  border: 1px solid var(--border-soft);
  box-shadow: var(--shadow-dock);
  font-size: 0.75rem;
  line-height: 1.5;
  color: var(--text-1);
  white-space: pre-wrap;
  word-break: break-word;
  pointer-events: none;
}
/* 有描述时放宽一点：Markdown 列表/引用在 340px 里换行太碎 */
.todo-tip:has(.todo-tip-md) {
  max-width: 420px;
}
.todo-tip-title {
  font-weight: 600;
  margin-bottom: 4px;
}
/* 描述正文（v-html 注入，标记不在本组件作用域内 → 必须 :deep） */
.todo-tip-md {
  white-space: normal;
}
.todo-tip-md :deep(p) {
  margin: 0 0 6px;
}
.todo-tip-md :deep(p:last-child) {
  margin-bottom: 0;
}
.todo-tip-md :deep(ul),
.todo-tip-md :deep(ol) {
  margin: 0 0 6px;
  padding-left: 18px;
}
.todo-tip-md :deep(li) {
  margin: 2px 0;
}
.todo-tip-md :deep(blockquote) {
  margin: 0 0 6px;
  padding: 2px 0 2px 8px;
  border-left: 2px solid var(--border-strong);
  color: var(--text-2);
}
.todo-tip-md :deep(code) {
  padding: 0 4px;
  border-radius: 4px;
  background: var(--bg-card-soft);
  font-size: 0.92em;
}
.todo-tip-md :deep(pre) {
  margin: 0 0 6px;
  padding: 6px 8px;
  border-radius: var(--radius-sm);
  background: var(--bg-card-soft);
  overflow-x: auto;
}
.todo-tip-md :deep(pre code) {
  padding: 0;
  background: transparent;
}
.todo-tip-md :deep(a) {
  color: var(--brand-500);
}
.todo-tip-md :deep(h1),
.todo-tip-md :deep(h2),
.todo-tip-md :deep(h3) {
  margin: 0 0 4px;
  font-size: 0.8125rem;
}
.todo-tip-md :deep(hr) {
  margin: 6px 0;
  border: none;
  border-top: 1px solid var(--border-soft);
}
.todo-tip-md :deep(img) {
  max-width: 100%;
}
.tip-enter-active,
.tip-leave-active {
  transition: opacity 0.15s ease-out, transform 0.15s ease-out;
}
.tip-enter-from,
.tip-leave-to {
  opacity: 0;
  transform: translateY(-4px);
}

/* ---- 附件行内轻量展示（B-5）：图缩略 22px / 文件回形针 chip；弹窗内才有增删入口 ---- */
.att-row {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  flex-wrap: wrap;
}
.att-thumb {
  width: 22px;
  height: 22px;
  padding: 0;
  border: none;
  border-radius: 6px;
  overflow: hidden;
  box-shadow: var(--shadow-item);
  cursor: zoom-in;
  background: var(--bg-card-soft);
  transition: transform 0.18s;
}
.att-thumb:hover {
  transform: translateY(-1px);
}
.att-thumb img {
  width: 100%;
  height: 100%;
  object-fit: cover;
  display: block;
}
.att-more {
  padding: 1px 7px;
  border-radius: var(--radius-pill);
  background: var(--bg-card-soft);
  color: var(--text-3);
  font-size: 0.625em;
  font-weight: 600;
  line-height: 14px;
}
.att-file {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  border: none;
  border-radius: var(--radius-pill);
  padding: 1px 8px;
  font-size: 0.625em;
  font-weight: 600;
  line-height: 14px;
  background: var(--bg-card-soft);
  color: var(--text-2);
  cursor: pointer;
  transition: filter 0.18s, transform 0.18s;
  font-family: inherit;
  max-width: 160px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.att-file:hover {
  filter: brightness(0.96);
  transform: translateY(-1px);
}
.att-file:active {
  transform: scale(0.96);
}
.att-file svg {
  flex-shrink: 0;
  color: var(--text-3);
}
.att-file.stale {
  color: var(--text-3);
  text-decoration: line-through;
  cursor: not-allowed;
}

/* ---- 附件图片灯箱（Teleport 到 body，scoped 选择器够不到，用 :global）---- */
:global(.todo-att-lightbox) {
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
:global(.todo-att-lightbox img) {
  max-width: min(92vw, 1200px);
  max-height: 82vh;
  object-fit: contain;
  border-radius: var(--radius-lg);
  box-shadow: var(--shadow-dock);
}
:global(.todo-att-lightbox .lb-bar) {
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
:global(.todo-att-lightbox .lb-name) {
  max-width: 280px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-size: 12px;
  color: var(--text-2);
  padding: 0 4px;
}
:global(.todo-att-lightbox .lb-btn) {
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
:global(.todo-att-lightbox .lb-btn:hover) {
  background: var(--bg-card-soft);
  color: var(--text-1);
}

</style>
