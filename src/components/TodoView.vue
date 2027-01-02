<script setup lang="ts">
import { computed, inject, nextTick, onBeforeUnmount, onMounted, provide, ref, watch } from 'vue'
import { Check, CheckCheck, ChevronLeft, ChevronRight, CornerDownRight, Download, ListTodo, Plus, Trash2, X } from '@lucide/vue'
import { isTauri, tauriApi } from '../api/tauri'
import { useStore } from '../stores/workbench'
import type { Todo, TodoOccurrence, TodoTag } from '../api/tauri'
import { useTodoDrag } from '../composables/useTodoDrag'
import { useTodoRestore, todoAttachmentSnapshot } from '../composables/useTodoRestore'
import { sanitizeExportFilename } from '../utils/noteExport'
import { buildTodosMarkdown, type TodoExportItem } from '../utils/todoExport'
import { calendarCellLabel, calendarDayLabel, festivalOf } from '../utils/lunar'
import {
  VIEW_GROUP_META,
  addDays,
  calendarGrid,
  compareByOrder,
  compareChildOrder,
  doneAtLabel,
  doneMetaLabel,
  dueBadge,
  exportMonthKeyOf,
  fmtDueFull,
  fmtHM,
  fmtServerTimeFull,
  inDoneHorizon,
  inHorizon,
  isoKey,
  nextRepeatLabel,
  parseServerDate,
  repeatEndLabel,
  repeatLabel,
  startOfDay,
  viewGroupOf,
  type Horizon,
} from '../utils/todoSchedule'
import TodoRow from './TodoRow.vue'
import TodoEditDialog from './TodoEditDialog.vue'
import TodoExportDialog, { type TodoExportOptions, type TodoExportScope } from './TodoExportDialog.vue'
import ConfirmDialog from './ConfirmDialog.vue'
import AppSelect from './AppSelect.vue'

/**
 * 待办视图：宽窗左右同屏（列表 40% + 日历 60%），窄窗切单栏 + 双维工具栏。
 * 「范围」（今天/本周/本月/全部）与「展示形态」（列表/日历）是**两个正交维度**，
 * 窄窗只是把同屏改成切换，不会出现「切到日历就丢了范围」。
 * 周期规则的权威解释在 Rust 侧，这里只渲染 `expand_todo_occurrences` 的返回结果。
 */
const store = useStore()
const showToast = inject<(msg: string, action?: { label: string; onClick: () => void }) => void>(
  'showToast',
  () => {},
)

const WIDE_MIN = 720

const horizon = ref<Horizon>('week')
/** 展示形态：list = 列表（现状）/ quadrant = 四象限（左槽，Q7-E 定案）/ calendar = 日历（仅窄窗单栏）。宽窗右栏日历恒定 */
const mode = ref<'list' | 'calendar' | 'quadrant'>('list')
const tagFilter = ref<number[]>([])
const editing = ref<Todo | null>(null)
const editingOpen = ref(false)
const presetDue = ref<number | null>(null)
/** 行内确认弹窗（宿主层单实例）：子行只发请求，弹窗由这里唯一一份渲染 */
const rowConfirm = ref<{ todo: Todo; kids: number; onConfirm: () => void } | null>(null)
const rootRef = ref<HTMLElement | null>(null)
const narrow = ref(false)

// 日历游标（月视图用月初，周视图用周一）
const cursor = ref(new Date())
const calUnit = ref<'month' | 'week'>('month')
const occurrences = ref<TodoOccurrence[]>([])

/** 视图常驻（托盘驻留 / 开着过夜）时不能让「今天」停在挂载那一刻：
 *  分钟 tick 推进，跨午夜后分组（逾期/今天/本周）、日历高亮与逾期徽标才跟着走。
 *  与 ClockCard 的 minuteTick 同一口径，只在日期真的变了才赋值。 */
const today = ref(new Date())
let dayTimer: ReturnType<typeof setInterval> | null = null

const HORIZONS: Array<{ key: Horizon; label: string }> = [
  { key: 'today', label: '今天' },
  { key: 'week', label: '本周' },
  { key: 'month', label: '本月' },
  { key: 'all', label: '全部' },
]

const allTags = computed(() => store.state.todoTags)

/** 完成状态筛选：默认 = 未完成 + 已完成（横线分隔），另可选只看未完成 / 只看已完成。
 *  单按钮下拉（AppSelect），默认显示「默认」。 */
type DoneFilter = 'all' | 'pending' | 'done'
const DONE_FILTER_OPTIONS: { value: DoneFilter; label: string }[] = [
  { value: 'all', label: '默认' },
  { value: 'pending', label: '未完成' },
  { value: 'done', label: '已完成' },
]
const DONE_FILTER_TEXT: Record<DoneFilter, string> = {
  all: '未完成 + 已完成',
  pending: '未完成',
  done: '已完成',
}
const doneFilter = ref<DoneFilter>('all')
function onDoneFilterChange(value: string) {
  if (value === 'all' || value === 'pending' || value === 'done') doneFilter.value = value
}

const topTodos = computed(() =>
  store.state.todos.filter((t) => t.parent_id == null),
)

const pendingVisible = computed(() =>
  topTodos.value.filter((t) => !t.done && hasTag(t) && inHorizon(t, horizon.value, today.value)),
)
const doneVisible = computed(() =>
  topTodos.value.filter((t) => t.done && hasTag(t) && inDoneHorizon(t, horizon.value, today.value)),
)
/** 当前完成状态筛选下展示的条目（默认两者拼接：未完成在前，已完成在后） */
const visible = computed(() => {
  if (doneFilter.value === 'pending') return pendingVisible.value
  if (doneFilter.value === 'done') return doneVisible.value
  return [...pendingVisible.value, ...doneVisible.value]
})

/** 标签命中（OR 语义：选中多个标签时任一命中即显示）。tagFilter 为空 = 不过滤。
 *  列表、日历真实条目、周期虚拟实例共用同一判定，保证两侧口径一致 */
function hasAnyTag(id: number): boolean {
  if (!tagFilter.value.length) return true
  const ids = store.todoTagIds(id)
  return tagFilter.value.some((tid) => ids.includes(tid))
}

function hasTag(t: Todo): boolean {
  return hasAnyTag(t.id)
}

/** 每个标签挂着的待办数（跟随当前完成状态、范围：chip 计数 = 点它会筛出多少条）：
 *  chip 上直接给计数，让「点标签 = 查待办」这件事一眼可见 */
const tagCounts = computed(() => {
  const map = new Map<number, number>()
  for (const t of visible.value) {
    for (const id of store.todoTagIds(t.id)) map.set(id, (map.get(id) ?? 0) + 1)
  }
  return map
})

/** 各范围档的命中数（与 visible 同一过滤基底，只换范围档）。范围切换只影响「未来日期」
 *  的条目——置顶/逾期在任何范围下都常显（inHorizon 的既定口径），待办多是这几类时
 *  列表肉眼无变化，容易被当成「切了没反应」；按钮上直接给计数，让筛选生效看得见。
 *  已完成换 inDoneHorizon（同一时间锚、无常显例外），按 doneFilter 决定把哪一类算进来 */
const horizonCounts = computed(() => {
  const map = new Map<Horizon, number>()
  for (const h of HORIZONS) {
    map.set(
      h.key,
      topTodos.value.filter((t) => {
        if (!hasTag(t)) return false
        if (doneFilter.value !== 'done' && !t.done && inHorizon(t, h.key, today.value)) return true
        if (doneFilter.value !== 'pending' && t.done && inDoneHorizon(t, h.key, today.value)) return true
        return false
      }).length,
    )
  }
  return map
})

/** 把一个集合按时间桶分组（置顶 → 逾期 → 今天 → 本周 → 本月 → 以后 → 无日期） */
function groupTodos(items: Todo[]) {
  const buckets: Todo[][] = VIEW_GROUP_META.map(() => [])
  for (const t of items) buckets[viewGroupOf(t, today.value)].push(t)
  return VIEW_GROUP_META.map((meta, i) => ({
    label: meta.label,
    items: buckets[i].slice().sort(compareByOrder),
  })).filter((g) => g.items.length > 0)
}

const pendingGroups = computed(() => groupTodos(pendingVisible.value))
const doneGroups = computed(() => groupTodos(doneVisible.value))

/** 列表分段：默认态未完成段 → 横线分隔 → 已完成段；单选时只有对应一段且不显分隔线 */
const listSections = computed(() => {
  const sections: Array<{
    key: 'pending' | 'done'
    divider: string
    groups: ReturnType<typeof groupTodos>
  }> = []
  if (doneFilter.value !== 'done' && pendingGroups.value.length) {
    sections.push({ key: 'pending', divider: '', groups: pendingGroups.value })
  }
  if (doneFilter.value !== 'pending' && doneGroups.value.length) {
    sections.push({
      key: 'done',
      divider: doneFilter.value === 'all' ? '已完成' : '',
      groups: doneGroups.value,
    })
  }
  return sections
})

/** 当前列表/象限空态文案：跟着完成状态筛选说清为什么空 */
const emptyText = computed(() => {
  if (tagFilter.value.length) return '没有符合所选标签的待办'
  if (doneFilter.value === 'done') return '这个范围里没有已完成的待办'
  if (doneFilter.value === 'pending') return '这个范围里没有未完成的待办'
  return '这个范围里没有待办'
})

const kidsOf = computed(() => {
  const map = new Map<number, Todo[]>()
  for (const t of store.state.todos) {
    if (t.parent_id == null) continue
    const list = map.get(t.parent_id)
    if (list) list.push(t)
    else map.set(t.parent_id, [t])
  }
  for (const list of map.values()) list.sort(compareChildOrder)
  return map
})

// ---- 四象限（Q7-E 定案：象限居左，与列表共用左栏槽位）----
// 行是紧凑复刻（勾选 / 圆点循环 / 双击开编辑弹层 / 指针拖拽跨象限），不用 TodoRow：
// TodoRow 的指针逻辑被行内拖拽占用，叠层监听会打架；紧凑行也没有行内编辑的位置。
const QUADRANT_META = [
  { q: 1, name: '重要 · 紧急', cap: '立刻做' },
  { q: 2, name: '重要 · 不紧急', cap: '排期做' },
  { q: 3, name: '不重要 · 紧急', cap: '快速处理 / 委托' },
  { q: 4, name: '不重要 · 不紧急', cap: '酌情安排' },
] as const
const QUAD_BG = ['var(--c-red)', 'var(--c-blue)', 'var(--c-orange)', 'var(--c-gray)'] // 与 TodoRow.QUADRANT_BG 同源（vivid 色，壁纸透底下仍可辨）
function quadBg(q: number): string {
  return QUAD_BG[q - 1] ?? QUAD_BG[3]
}
function quadName(q: number): string {
  return QUADRANT_META[q - 1]?.name ?? ''
}
const quadrantGroups = computed(() =>
  QUADRANT_META.map((m) => ({
    ...m,
    // 与列表同一筛选口径（visible = 未完成 + 范围 + 标签），仅按象限换桶；组内同 compareByOrder
    items: visible.value.filter((t) => t.quadrant === m.q).sort(compareByOrder),
  })),
)
function kidsDoneCount(id: number): string {
  const kids = kidsOf.value.get(id) ?? []
  if (!kids.length) return ''
  return `${kids.filter((k) => k.done).length}/${kids.length}`
}

/** 象限内指针拖拽：按下行空白区起拖（>5px 激活），移动命中象限格高亮，松手改归置。
 *  勾选/圆点/子行内的交互元素不作为拖拽起点；未激活（原地点击）不拦截任何默认行为 */
const quadDragId = ref<number | null>(null)
const quadHover = ref<number | null>(null)
const quadBoardRef = ref<HTMLElement | null>(null)
let quadDragActive = false
let quadStartX = 0
let quadStartY = 0

function onQuadRowPointerdown(t: Todo, e: PointerEvent) {
  // 已完成条目在默认混合/已完成视图里只读展示，不参与象限间拖动
  if (e.button !== 0 || t.done) return
  const el = e.target as HTMLElement
  if (el.closest('button, input, textarea, a')) return
  quadDragId.value = t.id
  quadDragActive = false
  quadStartX = e.clientX
  quadStartY = e.clientY
  window.addEventListener('pointermove', onQuadPointermove)
  window.addEventListener('pointerup', onQuadPointerup, { once: true })
}

function onQuadPointermove(e: PointerEvent) {
  if (quadDragId.value == null) return
  if (!quadDragActive) {
    if (Math.hypot(e.clientX - quadStartX, e.clientY - quadStartY) < 5) return
    quadDragActive = true
  }
  const board = quadBoardRef.value
  if (!board) return
  let hit: number | null = null
  for (const c of board.querySelectorAll<HTMLElement>('[data-quad]')) {
    const r = c.getBoundingClientRect()
    if (e.clientX >= r.left && e.clientX <= r.right && e.clientY >= r.top && e.clientY <= r.bottom) {
      hit = Number(c.dataset.quad)
      break
    }
  }
  quadHover.value = hit
}

async function onQuadPointerup() {
  window.removeEventListener('pointermove', onQuadPointermove)
  const id = quadDragId.value
  const target = quadHover.value
  quadDragId.value = null
  quadHover.value = null
  if (!quadDragActive || id == null || target == null) return
  const t = store.state.todos.find((x) => x.id === id)
  if (!t || t.quadrant === target) return
  try {
    await store.setTodoQuadrant(id, target)
  } catch {
    showToast('象限没能保存，请重试')
  }
}

/** 紧凑行勾选：与列表行同一套语义（周期滚动/连带子项），复用 applyToggleTodo */
function toggleQuadTodo(t: Todo) {
  void applyToggleTodo(t).catch(() => showToast('没能保存，请重试'))
}
/** 圆点点击循环 1→2→3→4→1（与 TodoRow 圆点同一写入口） */
function cycleQuadQuadrant(t: Todo) {
  void store.setTodoQuadrant(t.id, (t.quadrant % 4) + 1).catch(() => showToast('象限没能保存，请重试'))
}

/** 日历：真实条目按 due_at 落格；**已完成也显示**——有截止落原日期，没截止落在完成当天
 *  （completed_at，UTC 字符串补 Z 解析），用删除线淡显。虚拟实例按命令返回时刻落格（虚线）。
 *  同格内未完成排在已完成前面。**含子待办**（Q12/Q13 定案）：设了截止的子待办与顶层同格
 *  同口径（点击开编辑、拖到别的日期改期都直接生效），无日期子待办维持不显示。 */
const realByDay = computed(() => {
  const map = new Map<string, Todo[]>()
  for (const t of store.state.todos) {
    // 与左侧列表同一标签过滤口径：筛选激活时日历也只显示命中条目
    if (!hasTag(t)) continue
    const at = t.due_at ?? (t.done ? parseServerDate(t.completed_at)?.getTime() ?? null : null)
    if (at == null) continue
    const key = isoKey(new Date(at))
    const list = map.get(key)
    if (list) list.push(t)
    else map.set(key, [t])
  }
  for (const list of map.values()) list.sort((a, b) => Number(a.done) - Number(b.done))
  return map
})

/** 含未完成逾期待办的日期（月历格淡红底，与工作台日历卡 TodoCalendarCard.overdueByDay
 *  同口径）：badgeOf 已把已完成排除；按**全量**条目判定，周期待办虚拟实例不参与
 *  （与 chip 的 late 口径一致），全部完成后自动消退。 */
const overdueByDay = computed(() => {
  const set = new Set<string>()
  for (const [key, list] of realByDay.value) {
    if (list.some((t) => badgeOf(t)?.kind === 'over')) set.add(key)
  }
  return set
})

const virtualByDay = computed(() => {
  const map = new Map<string, TodoOccurrence[]>()
  for (const o of occurrences.value) {
    // 周期实例跟着其本体条目的标签走（todo_id → 本体标签命中判定）
    if (!hasAnyTag(o.todo_id)) continue
    const key = isoKey(new Date(o.at_ms))
    const list = map.get(key)
    if (list) list.push(o)
    else map.set(key, [o])
  }
  return map
})

const titleOf = computed(() => {
  const map = new Map<number, string>()
  for (const t of store.state.todos) map.set(t.id, t.title)
  return map
})

/** 日历格内最多直接展示的条数：其余折叠成「…+N」——一格塞十来条会把月历撑爆，
 *  完整清单看格子下方的「当天明细」（点格子即达） */
const CELL_MAX_CHIPS = 2

/** 某个日期格要渲染的 chips：真实条目优先、周期虚拟实例补位，剩余计进折叠口 */
function chipsOf(key: string) {
  const real = realByDay.value.get(key) ?? []
  const virtual = virtualByDay.value.get(key) ?? []
  const shownReal = real.slice(0, CELL_MAX_CHIPS)
  const shownVirtual = virtual.slice(0, CELL_MAX_CHIPS - shownReal.length)
  return {
    real: shownReal,
    virtual: shownVirtual,
    extra: real.length + virtual.length - shownReal.length - shownVirtual.length,
  }
}

/** 日历下方「选中那天」的待办清单：点格子切换（默认今天） */
const selectedDay = ref(isoKey(new Date()))
const selectedDayLabel = computed(() => {
  const [y, m, d] = selectedDay.value.split('-').map(Number)
  return `${y} 年 ${m} 月 ${d} 日`
})
const selectedTodos = computed<Todo[]>(() => realByDay.value.get(selectedDay.value) ?? [])

/** 日历下方「选中那天」的待办明细：未完成在前、已完成在后。
 *  两段各自**按父子分组成缩进行**（父子关系在明细里必须能一眼看出来）：
 *  子待办紧跟在所属父行下面、缩进一档；父不在当天（或分在另一段）的子待办
 *  降为顶级行展示，但带「归属：父标题」标注，不让它变成无主的孤儿。 */
interface DayRowItem {
  todo: Todo
  /** 0 = 顶级行，1 = 缩进子行（其父就在上一行） */
  depth: 0 | 1
  /** 子待办但父不在当前段时，父标题（用于归属标注） */
  parentTitle?: string
}

/** 单段（未完成/已完成）内：按「父 → 其子」聚簇拍平为带深度的行列表。
 *  子待办排序沿用 compareChildOrder（与列表/卡片同一口径）。 */
function buildDayRows(list: Todo[]): DayRowItem[] {
  const ids = new Set(list.map((t) => t.id))
  const kidsByParent = new Map<number, Todo[]>()
  const topLevel: Todo[] = []
  for (const t of list) {
    if (t.parent_id != null && ids.has(t.parent_id)) {
      const arr = kidsByParent.get(t.parent_id)
      if (arr) arr.push(t)
      else kidsByParent.set(t.parent_id, [t])
    } else {
      topLevel.push(t)
    }
  }
  const rows: DayRowItem[] = []
  for (const t of topLevel) {
    rows.push({
      todo: t,
      depth: 0,
      // 父不在本段（跨天 / 跨完成状态）时，标出归属
      parentTitle: t.parent_id != null ? titleOf.value.get(t.parent_id) : undefined,
    })
    const kids = kidsByParent.get(t.id)
    if (kids?.length) {
      for (const k of kids.slice().sort(compareChildOrder)) rows.push({ todo: k, depth: 1 })
    }
  }
  return rows
}

/** 两段各自成组：完成时间只出现在已完成段里，不和「几点截止」混排 */
const selectedDayParts = computed(() => {
  const list = selectedTodos.value
  return {
    undone: buildDayRows(list.filter((t) => !t.done)),
    done: buildDayRows(list.filter((t) => t.done)),
  }
})

/**
 * 已完成行的时间文案：完成日 = 选中日时只给时刻；跨天完成给相对日期，
 * 避免把「另一天做完的」误读成当天完成。有原截止的补「原定 HH:MM」。
 */
function doneRowTime(t: Todo): string {
  const doneDate = parseServerDate(t.completed_at)
  const doneLabel = doneAtLabel(t.completed_at, today.value)
  const doneText = !doneDate
    ? '已完成'
    : isoKey(doneDate) === selectedDay.value
      ? `完成于 ${fmtHM(doneDate.getTime())}`
      : `完成于 ${doneLabel?.text ?? ''}`
  if (t.due_at == null) return doneText
  const due = new Date(t.due_at)
  const endOfDay = due.getHours() === 23 && due.getMinutes() > 50
  return `${endOfDay ? '' : `原定 ${fmtHM(t.due_at)} · `}${doneText}`
}

const cells = computed(() => calendarGrid(cursor.value, today.value))

const monthLabel = computed(
  () => `${cursor.value.getFullYear()} 年 ${cursor.value.getMonth() + 1} 月`,
)

const weekLabel = computed(() => {
  const start = weekStart(cursor.value)
  const end = new Date(start)
  end.setDate(end.getDate() + 6)
  return `${start.getMonth() + 1}月${start.getDate()}日 – ${end.getMonth() + 1}月${end.getDate()}日`
})

function weekStart(d: Date): Date {
  const x = new Date(d)
  x.setHours(0, 0, 0, 0)
  x.setDate(x.getDate() - ((x.getDay() + 6) % 7))
  return x
}

/** 周视图显示的 7 天 */
const weekCells = computed(() => {
  const start = weekStart(cursor.value)
  return Array.from({ length: 7 }, (_, i) => {
    const d = new Date(start)
    d.setDate(d.getDate() + i)
    return { key: isoKey(d), date: d }
  })
})

/** 日历格标签：key → 组合标签（节日 > 节气 > 初一月名 > 农历日名，口径全在 utils/lunar），
 *  节日另入 fests 供红字样式。月视图 42 格与周视图 7 格共用；两处都算——周视图跨月边界的
 *  周不全在月网格覆盖内。 */
const calLabels = computed(() => {
  const labels = new Map<string, string>()
  const fests = new Set<string>()
  const put = (date: Date, key: string) => {
    const label = calendarCellLabel(date)
    if (label) labels.set(key, label)
    if (festivalOf(date)) fests.add(key)
  }
  for (const c of cells.value) put(new Date(`${c.key}T00:00:00`), c.key)
  for (const c of weekCells.value) put(c.date, c.key)
  return { labels, fests }
})

/** 当天明细头部标签：节日 > 节气 > 完整农历（如「九月廿九」） */
const selectedDayCal = computed(() => calendarDayLabel(new Date(`${selectedDay.value}T00:00:00`)))

/** 周期实例请求序号：快速翻月/切周时先发的响应可能后到，旧月份结果会盖掉新月份 */
let occurrenceSeq = 0

async function loadOccurrences() {
  const from = calendarGrid(cursor.value, today.value)[0]
  const first = new Date(`${from.key}T00:00:00`)
  const to = new Date(first)
  to.setDate(to.getDate() + 42)
  const seq = ++occurrenceSeq
  try {
    const list = await store.expandTodoOccurrences(first.getTime(), to.getTime() - 1)
    // 已有更新的请求在途：丢弃这次结果，否则日历会闪回旧月份的实例
    if (seq !== occurrenceSeq) return
    occurrences.value = list
  } catch {
    if (seq !== occurrenceSeq) return
    occurrences.value = []
    showToast('周期待办实例没能算出来，日历上的虚线可能不全')
  }
}

/** 周期规则签名：勾掉一轮（due_at 前移）/ 改规则 / 新建周期待办之后，
 *  日历上的虚线虚拟实例必须重算——它们是按 due_at 现算的，不重算会留下错位的旧实例
 *  （与工作台日历卡 TodoCalendarCard 同一口径）。 */
const repeatSignature = computed(() =>
  store.state.todos
    .filter((t) => t.parent_id == null && !t.done && t.repeat_mode !== 'once')
    .map((t) => `${t.id}:${t.due_at}:${t.repeat_mode}:${t.repeat_done_count}`)
    .join('|'),
)

watch([cursor, calUnit, today, repeatSignature], () => void loadOccurrences())

onMounted(() => {
  void loadOccurrences()
  updateNarrow()
  // 观察根元素尺寸而非 window resize：侧栏收起/展开时窗口尺寸不变、内容区却变宽，
  // window 的 resize 根本不触发（useDashboardLayout 已有同款先例）
  if (typeof ResizeObserver !== 'undefined') {
    ro = new ResizeObserver(updateNarrow)
    if (rootRef.value) ro.observe(rootRef.value)
  } else if (typeof window !== 'undefined') {
    window.addEventListener('resize', updateNarrow)
  }
  dayTimer = setInterval(() => {
    const d = new Date()
    if (d.toDateString() !== today.value.toDateString()) today.value = d
  }, 60_000)
})

onBeforeUnmount(() => {
  ro?.disconnect()
  ro = null
  if (typeof window !== 'undefined') window.removeEventListener('resize', updateNarrow)
  if (dayTimer) clearInterval(dayTimer)
  // 拖拽途中切走视图（组件卸载）时把 window 级指针监听一并摘掉，避免残留在全局
  onChipPointerUp()
})

let ro: ResizeObserver | null = null

function updateNarrow() {
  const w = rootRef.value?.clientWidth ?? window.innerWidth
  const next = w < WIDE_MIN
  // 只在真的翻转时赋值：否则 RO 回调 → 改 narrow → 布局变化 → 再次回调，空转
  if (next !== narrow.value) narrow.value = next
}

function shift(delta: number) {
  const d = new Date(cursor.value)
  if (calUnit.value === 'month') d.setMonth(d.getMonth() + delta, 1)
  else d.setDate(d.getDate() + delta * 7)
  cursor.value = d
}

function goToday() {
  cursor.value = new Date()
}

function openNew(dueMs: number | null = null) {
  editing.value = null
  presetDue.value = dueMs
  editingOpen.value = true
}

function openEdit(t: Todo) {
  editing.value = t
  presetDue.value = null
  editingOpen.value = true
}

/** 统一兜底：IPC 失败给一句提示，别让失败只停在控制台（用户会以为点了没反应） */
function run(p: Promise<unknown>, msg = '操作失败，请重试') {
  void p.catch(() => showToast(msg))
}

/** 行内确认弹窗的回调：勾父带子 / 删除的二次确认都经这里（子行只发请求） */
function onRowConfirm() {
  const c = rowConfirm.value
  rowConfirm.value = null
  if (c) void c.onConfirm()
}

// ---- 删除（父条目级联删子）+ 撤销恢复，由 TodoRow 经 provide 调用 ----
// 与 TodoCard 同一套语义（同一份 useTodoRestore）：删除是不可逆操作，给一条可撤销提示兜住误点。
const restoreTodo = useTodoRestore()
/** 在途删除：明细行的删除按钮快速双击会连发两次 click，防重复提交 */
const removingIds = new Set<number>()

async function removeTodo(t: Todo) {
  if (removingIds.has(t.id) || !store.state.todos.some((x) => x.id === t.id)) return
  removingIds.add(t.id)
  const kids = store.state.todos.filter((x) => x.parent_id === t.id)
  // 标签关联是 ON DELETE CASCADE，删除后查不回来 → 删前先抓快照；
  // 附件目录同样会随删除移入 .trash，快照一并删前抓（与 TodoCard 同口径）
  const tagIds = store.todoTagIds(t.id)
  const attachmentSnap = todoAttachmentSnapshot(store, [t.id, ...kids.map((k) => k.id)])
  try {
    await store.deleteTodo(t.id)
  } catch {
    showToast('删除失败，请重试')
    return
  } finally {
    removingIds.delete(t.id)
  }
  showToast(
    kids.length ? `已删除「${t.title}」及 ${kids.length} 条子待办` : `已删除「${t.title}」`,
    {
      label: '撤销',
      onClick: () => void restoreTodo(t, kids, tagIds, attachmentSnap).catch(() => showToast('恢复失败，请重试')),
    },
  )
}

// ---- 行渲染全部交给 TodoRow（与卡片/浮窗同一份），这里只提供宿主能力 ----
provide('todoOpenSchedule', (t: Todo) => openEdit(t))
provide('todoRemoveTodo', removeTodo)
provide('todoChildren', kidsOf)
/** 当前展示的是未完成还是已完成（子待办拖拽仅在未完成视图开放，同卡片约束）。
 *  默认混合态下按「未完成」处理拖拽能力，已完成行由 TodoRow / 下面的包装函数逐个拦掉 */
const todoViewRef = computed<'pending' | 'done'>(() => (doneFilter.value === 'done' ? 'done' : 'pending'))
provide('todoView', todoViewRef)
provide('todoRowConfirm', (todo: Todo, kids: number, onConfirm: () => void) => {
  rowConfirm.value = { todo, kids, onConfirm }
})

// ---- 组内上下拖动排序（逻辑在 useTodoDrag，与卡片共用）----
const bodyRef = ref<HTMLElement | null>(null)
const {
  dragId: rowDragId,
  lineTop: dragLineTop,
  onRowPointerDown: onRowDragStartRaw,
} = useTodoDrag({
  bodyRef,
  // 拖拽只在未完成集合里发生：默认混合态下也要忽略排在后面的已完成行；
  // 只传 pendingGroups 就天然把落点限制在未完成分组内
  groups: pendingGroups,
  labelOf: (t) => VIEW_GROUP_META[viewGroupOf(t, today.value)].label,
  // 已完成单独视图里顺序没有意义（分组也是按完成状态来的），不开放拖拽
  enabled: () => doneFilter.value !== 'done',
  reorder: (ids) => void store.reorderTodos(ids),
  // 一级拖到另一条中部 = 变为其子待办（有子待办的一级不可整体改挂，保持纯排序）
  childIdsOf: (pid) => kidsOf.value.get(pid)?.map((t) => t.id) ?? [],
  nestable: (id) => !(kidsOf.value.get(id)?.length),
  moveChild: (id, pid, ids) => {
    void store
      .moveTodoChild(id, pid, ids)
      .then(() => {
        const parent = store.state.todos.find((t) => t.id === pid)
        showToast(parent ? `已移到「${parent.title}」下作为子待办` : '已移为子待办', {
          label: '撤销',
          onClick: () => void store.detachTodoChild(id).catch(() => showToast('恢复失败，请重试')),
        })
      })
      .catch(() => showToast('移动失败，请重试'))
  },
})
/** 默认混合态下已完成行也在列表里：拖拽入口按行拦掉 done，只让未完成行参与排序 */
function onRowDragStart(t: Todo, e: PointerEvent) {
  if (t.done) return
  onRowDragStartRaw(t, e)
}
provide('todoDragStart', onRowDragStart)
provide('todoDragId', rowDragId)

function toggleTagFilter(id: number) {
  const i = tagFilter.value.indexOf(id)
  if (i >= 0) tagFilter.value.splice(i, 1)
  else tagFilter.value.push(id)
}

async function removeTag(id: number) {
  try {
    await store.deleteTodoTag(id)
    tagFilter.value = tagFilter.value.filter((x) => x !== id)
  } catch {
    showToast('标签没能删除，请重试')
  }
}

/** 删标签会从所有待办上摘掉它，先确认（点 chip 上的 × 不再直接删） */
const removingTag = ref<TodoTag | null>(null)

function confirmRemoveTag() {
  const tag = removingTag.value
  removingTag.value = null
  if (tag) void removeTag(tag.id)
}

// ---- 一键完成逾期：未完成且截止日已过的待办（含子待办，Q13 定案），逐条走行勾选的同一套语义 ----
// 口径与列表「逾期」分组一致（dueBadge kind='over'，按天判定：截止日早于今天才算逾期）
const overdueTodos = computed(() =>
  store.state.todos.filter((t) => !t.done && dueBadge(t, today.value)?.kind === 'over'),
)

const overdueConfirm = ref(false)
let completingOverdue = false

/** 确认弹窗文案：「周期滚到下一轮」「子待办一并完成」只在真的会发生时说 */
const overdueConfirmMessage = computed(() => {
  const list = overdueTodos.value
  const parts = [`共 ${list.length} 条逾期待办将标记为完成`]
  if (list.some((t) => t.repeat_mode !== 'once')) parts.push('周期待办会滚到下一轮')
  if (list.some((t) => kidsOf.value.get(t.id)?.some((k) => !k.done))) parts.push('其下未完成的子待办一并完成')
  return `${parts.join('，')}。`
})

function askCompleteOverdue() {
  if (overdueTodos.value.length) overdueConfirm.value = true
}

/**
 * 行勾选的完整语义（与 TodoRow.applyToggle 同一套，别各写一份）：
 * 周期待办 = 「完成本轮」、截止滚到下一轮（带撤销提示）；普通待办 = 翻转完成，
 * 勾上时未完成子待办一并勾上（取消完成不连带走子待办）。
 * `quiet` = 批量场景：不逐条弹「已滚到…」的撤销提示，由调用方统一汇报。
 */
async function applyToggleTodo(t: Todo, quiet = false): Promise<void> {
  const wasDone = t.done
  if (!wasDone && t.repeat_mode !== 'once') {
    const updated = await store.completeTodoRecurring(t.id)
    if (updated && !quiet) {
      const next = updated.repeat_mode === 'once' ? '周期已结束' : `已滚到 ${nextRepeatLabel(updated, new Date())}`
      showToast(next, { label: '撤销', onClick: () => void store.undoTodoRecurring(t.id) })
    }
    return
  }
  await store.toggleTodo(t.id)
  if (wasDone) return
  for (const k of kidsOf.value.get(t.id) ?? []) {
    if (!k.done) await store.toggleTodo(k.id)
  }
}

async function completeOverdue() {
  overdueConfirm.value = false
  if (completingOverdue) return
  const list = overdueTodos.value
  if (!list.length) return
  completingOverdue = true
  let ok = 0
  try {
    // 单条失败不中断整批，结尾统一汇报成功数。子待办只翻转（不进周期滚动）；
    // 父条目完成会连带勾掉未完成子项，循环里对已完成的条目直接跳过，防止 toggle 翻回去
    for (const t of list) {
      try {
        if (store.state.todos.find((x) => x.id === t.id)?.done) continue
        if (t.parent_id != null) await store.toggleTodo(t.id)
        else await applyToggleTodo(t, true)
        ok++
      } catch {
        // 继续处理下一条
      }
    }
  } finally {
    completingOverdue = false
  }
  showToast(ok === list.length ? `已处理 ${ok} 条逾期待办` : `已处理 ${ok}/${list.length} 条，其余没能完成，请重试`)
}

// ---- 一键导出（弹窗三维度：内容 未完成/已完成/全部 × 年月 × 格式 Markdown/Excel，
//      外加「仅当前列表范围」勾选跟随视图的时间范围与标签筛选；2026-12-30 自「仅全部范围弹窗、
//      仅 Markdown」改版，弹窗 UI 在 TodoExportDialog） ----

const exporting = ref(false)
const exportAsk = ref(false)
/** 弹窗选项：打开时重置内容/年月/范围默认值，格式会话内记住（用户选定 Excel 后下次仍是 Excel） */
const exportOpts = ref<TodoExportOptions>({ scope: 'all', month: '', format: 'markdown', limitView: false })

/** 「全部待办」清单：不看范围/标签/未完成-已完成形态，全量顶级待办。
 *  已完成按完成时间倒序——「回顾上周做完了什么」直接读这段 */
const exportAllTodos = computed(() => {
  const tops = store.state.todos.filter((t) => t.parent_id == null)
  const doneMs = (t: Todo) => parseServerDate(t.completed_at)?.getTime() ?? 0
  return {
    undone: tops.filter((t) => !t.done).sort(compareByOrder),
    done: tops.filter((t) => t.done).sort((a, b) => doneMs(b) - doneMs(a)),
  }
})
const exportAllCount = computed(
  () => exportAllTodos.value.undone.length + exportAllTodos.value.done.length,
)

/** 导出按钮可用性：还有待办就能导——弹窗里随时可切「全部」，不受当前形态/范围筛空影响 */
const canExport = computed(() => exportAllCount.value > 0)

/** 视图当前可引用的「列表范围」：时间范围非「全部」或带标签筛选才有意义（如「本周 · 标签：工作」） */
const exportViewScope = computed(() => {
  const horizonLabel =
    horizon.value === 'all' ? '' : (HORIZONS.find((h) => h.key === horizon.value)?.label ?? '')
  const names = allTags.value
    .filter((t) => tagFilter.value.includes(t.id))
    .map((t) => t.name)
  const tagLabel = names.length ? `标签：${names.join('、')}` : ''
  const parts = [horizonLabel, tagLabel].filter(Boolean)
  return { active: parts.length > 0, horizonLabel, tagLabel, label: parts.join(' · ') }
})

/** 年月下拉：全部时间 + 全量待办里出现过的年月倒序。选项固定不随「内容」切换——
 *  否则选中某月后它可能从列表里消失，想换月只能先切回「全部」 */
const exportMonthOptions = computed(() => {
  const keys = new Set<string>()
  for (const t of [...exportAllTodos.value.undone, ...exportAllTodos.value.done]) {
    const k = exportMonthKeyOf(t)
    if (k) keys.add(k)
  }
  return [
    { value: '', label: '全部时间' },
    ...[...keys].sort().reverse().map((k) => ({ value: k, label: exportMonthLabel(k) })),
  ]
})

/** `YYYY-MM` → 「2026年11月」（月份去前导零） */
function exportMonthLabel(key: string): string {
  const [y, m] = key.split('-')
  return `${y}年${Number(m)}月`
}

const EXPORT_SCOPE_TEXT: Record<TodoExportScope, string> = {
  pending: '未完成',
  done: '已完成',
  all: '全部待办',
}

/** 当前弹窗选项下的导出数据（弹窗条数与真正导出同一份计算，所见即所得）：
 *  条目池（全量 / 视图范围）→ 内容按状态切 → 年月过滤 → 分组。
 *  分组统一口径：未完成按时间桶（置顶/逾期/今天/本周/本月/以后/无日期），已完成单独一组按完成时间倒序——
 *  两类混在同一时间桶里读不出「做完了什么」 */
const exportPlan = computed<{
  groups: Array<{ label: string; items: TodoExportItem[] }>
  total: number
  /** 文件名里的范围段：内容 [+ 视图时间范围] [+ 年月] */
  fileScope: string
  meta: { scope: string; filters: string[] }
}>(() => {
  const { scope, month, limitView } = exportOpts.value
  const useView = limitView && exportViewScope.value.active
  const pool = useView
    ? topTodos.value.filter((t) =>
        hasTag(t)
        && (t.done ? inDoneHorizon(t, horizon.value, today.value) : inHorizon(t, horizon.value, today.value)),
      )
    : [...exportAllTodos.value.undone, ...exportAllTodos.value.done]
  const picked = pool.filter((t) => {
    if (scope === 'pending' && t.done) return false
    if (scope === 'done' && !t.done) return false
    if (month && exportMonthKeyOf(t) !== month) return false
    return true
  })
  const undone = picked.filter((t) => !t.done)
  const doneMs = (t: Todo) => parseServerDate(t.completed_at)?.getTime() ?? 0
  const done = picked.filter((t) => t.done).sort((a, b) => doneMs(b) - doneMs(a))
  const buckets: Todo[][] = VIEW_GROUP_META.map(() => [])
  for (const t of undone) buckets[viewGroupOf(t, today.value)].push(t)
  const groups: Array<{ label: string; items: TodoExportItem[] }> = []
  VIEW_GROUP_META.forEach((meta, i) => {
    const items = buckets[i].slice().sort(compareByOrder)
    if (items.length) groups.push({ label: meta.label, items: items.map((t) => toExportItem(t)) })
  })
  if (done.length) groups.push({ label: '已完成', items: done.map((t) => toExportItem(t)) })

  const filters: string[] = []
  if (useView) {
    if (exportViewScope.value.horizonLabel) filters.push(exportViewScope.value.horizonLabel)
    if (exportViewScope.value.tagLabel) filters.push(exportViewScope.value.tagLabel)
  }
  filters.push(DONE_FILTER_TEXT[scope])
  const monthLabel = month ? exportMonthLabel(month) : ''
  if (monthLabel) filters.push(monthLabel)
  const fileParts = [EXPORT_SCOPE_TEXT[scope]]
  if (useView && exportViewScope.value.horizonLabel) fileParts.push(exportViewScope.value.horizonLabel)
  if (monthLabel) fileParts.push(monthLabel)
  return {
    groups,
    total: picked.length,
    fileScope: fileParts.join('_'),
    meta: { scope: EXPORT_SCOPE_TEXT[scope], filters },
  }
})

/** 导出入口：始终弹选项窗（内容 / 年月 / 格式 / 范围）。默认值跟随视图所见——
 *  完成状态筛选是什么内容就选什么；视图带范围或标签时默认「仅当前列表范围」 */
function openExport() {
  if (!isTauri() || exporting.value || !canExport.value) return
  exportOpts.value.scope =
    doneFilter.value === 'pending' ? 'pending' : doneFilter.value === 'done' ? 'done' : 'all'
  exportOpts.value.month = ''
  exportOpts.value.limitView = exportViewScope.value.active
  exportAsk.value = true
}

function closeExportAsk() {
  exportAsk.value = false
}

/** 四象限文案：Excel「优先级」列四档全写（独立成列后第四档也要能筛）；行内徽标省略默认档 */
const QUADRANT_EXPORT_TEXT: Record<number, string> = {
  1: '重要紧急',
  2: '重要不紧急',
  3: '不重要紧急',
  4: '不重要不紧急',
}

/** Todo → 导出条目。日期一律用绝对时间（「今天 18:00」写进文件就失去意义了）；
 *  创建时间必带且标注为「创建」，截止/完成/周期文案与行内一致，子待办递归带出。
 *  badges 给 Markdown 的圆括号，结构化字段（createdAt/dueAt/…）给 Excel 的独立列，两处文案同源 */
function toExportItem(t: Todo): TodoExportItem {
  // 创建时间放第一位：它是每条待办都有的基线时间，先读到「什么时候提的这件事」，
  // 再看截止/完成才有对照。标签文案明写「创建」二字，避免与截止/完成混为一谈。
  const created = fmtServerTimeFull(t.created_at)
  const badges: string[] = [created ? `创建 ${created}` : '创建时间未知']
  const completedAt = t.done ? fmtServerTimeFull(t.completed_at) : null
  if (t.done) {
    const done = doneAtLabel(t.completed_at, today.value)
    badges.push(done ? `已完成 ${done.full}` : '已完成')
  } else if (t.due_at != null) {
    badges.push(`截止 ${fmtDueFull(t.due_at)}`)
  }
  const quadrant = QUADRANT_EXPORT_TEXT[t.quadrant]
  if (t.quadrant >= 1 && t.quadrant <= 3 && quadrant) badges.push(quadrant)
  let repeat: string | undefined
  if (t.repeat_mode !== 'once') {
    const rl = repeatLabel(t)
    const end = repeatEndLabel(t)
    repeat = end ? `${rl}（${end}）` : rl
    badges.push(repeat)
  }
  const tagNames = store
    .todoTagIds(t.id)
    .map((id) => allTags.value.find((x) => x.id === id)?.name ?? '')
    .filter(Boolean)
  return {
    title: t.title,
    done: t.done,
    badges,
    tagNames,
    children: (kidsOf.value.get(t.id) ?? []).map((k) => toExportItem(k)),
    description: t.description.trim() || undefined,
    createdAt: created ?? undefined,
    dueAt: t.due_at != null ? fmtDueFull(t.due_at) : undefined,
    completedAt: completedAt ?? undefined,
    quadrant,
    repeat,
  }
}

/**
 * 导出确认：弹窗收起 → 保存对话框选路径 → 按格式落盘（Markdown 文本 / Excel base64 过桥）。
 * 数据来自 exportPlan（与弹窗里显示的条数同一份计算）。
 */
async function doExport() {
  exportAsk.value = false
  if (!isTauri() || exporting.value) return
  // 守卫覆盖**整个流程**（含保存对话框打开期间）：原先只在落盘阶段置 exporting，
  // 对话框开着时再点一次导出会叠出第二个同级对话框，用户不知道该关哪个。
  // 用 try/finally 统一复位，任何 return / 抛错路径都不会把按钮永久锁死。
  exporting.value = true
  let reopen = false
  try {
    reopen = await runExport()
  } finally {
    exporting.value = false
  }
  // 保存对话框被取消：回到选项窗（用户多半是想换个内容/年月/格式再来），选项原样保留
  if (reopen) exportAsk.value = true
}

/** 导出的主体（不含守卫）：调用方已确保单次执行、且会复位 exporting。
 *  返回 true 表示保存对话框没拿到路径（取消/打不开），调用方据此重开选项窗 */
async function runExport(): Promise<boolean> {
  const now = new Date()
  const p2 = (n: number) => String(n).padStart(2, '0')
  const stamp = `${now.getFullYear()}年${now.getMonth() + 1}月${now.getDate()}日 ${p2(now.getHours())}:${p2(now.getMinutes())}`
  const date = `${now.getFullYear()}-${p2(now.getMonth() + 1)}-${p2(now.getDate())}`
  const { groups, total, fileScope, meta } = exportPlan.value
  const excel = exportOpts.value.format === 'excel'
  const ext = excel ? 'xlsx' : 'md'

  let path: string | null = null
  try {
    // 保存对话框走 Rust 侧命令（plugin-dialog 的 JS save() 在 dev 的 localhost 页面
    // 会被能力 ACL 拒绝且无任何反馈，表现为「点了没反应」；Rust 侧无此问题）
    path = await tauriApi.pickSavePath(
      sanitizeExportFilename(`待办导出_${fileScope}_${date}`, ext),
      { name: excel ? 'Excel 工作簿' : 'Markdown', ext },
    )
  } catch (e) {
    // 对话框都打不开必须明说，静默吞掉在用户眼里就是「点了没反应」
    showToast(`无法打开保存对话框：${typeof e === 'string' ? e : String(e)}`)
    return true
  }
  if (typeof path !== 'string' || !path) return true
  try {
    if (excel) {
      // exceljs 动态 import：与表格笔记同一分包口径，不把重依赖带进待办视图主 chunk
      const { buildTodosXlsxBase64 } = await import('../utils/todoExportSheet')
      await tauriApi.exportTodosFile(path, await buildTodosXlsxBase64({ ...meta, time: stamp }, groups))
    } else {
      await tauriApi.exportTodos(path, buildTodosMarkdown({ ...meta, time: stamp }, groups))
    }
    // toast 只回显文件名：完整路径是用户刚在对话框里选的，全路径在窄面板下占满整行
    const fileName = path.split(/[\\/]/).pop() ?? path
    showToast(`已导出 ${total} 条 → ${fileName}`)
  } catch (e) {
    showToast(`导出失败：${typeof e === 'string' ? e : String(e)}`)
  }
  return false
}

// ---- 加日记（内联输入框，与工作台日记卡同一交互习惯） ----

const diaryOpen = ref(false)
const diaryDraft = ref('')
const diarySaving = ref(false)
const diaryInputEl = ref<HTMLTextAreaElement | null>(null)

function toggleDiary() {
  diaryOpen.value = !diaryOpen.value
  if (diaryOpen.value) {
    nextTick(() => {
      const el = diaryInputEl.value
      el?.focus()
      el?.scrollIntoView({ block: 'nearest' })
    })
  }
}

/** 单行起、随内容长高；+2 补 border-box 上下边框（与 DiaryCard.autosize 同款） */
function autosizeDiary() {
  const el = diaryInputEl.value
  if (!el) return
  el.style.height = 'auto'
  el.style.height = `${el.scrollHeight + 2}px`
}
watch(diaryDraft, () => autosizeDiary())

/** 日记标题 = 日历选中那天「YYYY年M月D日」：在这天明细下记的日记就归属这天 */
function diaryTitleOfSelectedDay(): string {
  const [y, m, d] = selectedDay.value.split('-').map(Number)
  return `${y}年${m}月${d}日`
}

/** 回车存入速记「日记」文件夹（查找/建夹/落库统一在 store.saveDiaryEntry）；
 *  成功清空可连记，失败保留原文；失焦不保存不收起（多行草稿保护，同日记卡只认显式回车） */
async function saveDiary() {
  const content = diaryDraft.value
  if (diarySaving.value || !content.trim()) return
  diarySaving.value = true
  try {
    await store.saveDiaryEntry(content, diaryTitleOfSelectedDay())
    diaryDraft.value = ''
    nextTick(autosizeDiary)
    showToast('已存入速记「日记」文件夹')
  } catch (e) {
    console.error('save diary failed:', e)
    showToast('日记保存失败，请重试')
  } finally {
    diarySaving.value = false
  }
}

/** 回车保存（Shift+Enter 换行）；Esc 收起（IME 组合中不拦，留给取消选字）。收起保留草稿 */
function onDiaryKeydown(e: KeyboardEvent) {
  if (e.isComposing) return
  if (e.key === 'Enter') {
    if (e.shiftKey) return
    e.preventDefault()
    void saveDiary()
  } else if (e.key === 'Escape') {
    e.preventDefault()
    diaryOpen.value = false
  }
}

/** 日历当天明细里正在提交的那几条（防连点把同一条连续翻转两次，同 TodoRow 的 busy；
 *  用集合而不是单个 id：同一时刻勾掉几条是正常操作，不该互相挡住） */
const dayToggling = ref<Set<number>>(new Set())

/**
 * 点日历当天明细**前方圆点** = 完成/取消完成（行其余区域仍是打开编辑，见 template）。
 * 勾父带子：有未完成子待办时先确认——静默连勾用户看不见（与行勾选同款弹窗，宿主层单实例）。
 */
function toggleDayTodo(t: Todo) {
  if (!t.done) {
    const undone = (kidsOf.value.get(t.id) ?? []).filter((k) => !k.done)
    if (undone.length) {
      rowConfirm.value = { todo: t, kids: undone.length, onConfirm: () => void applyDayToggle(t) }
      return
    }
  }
  void applyDayToggle(t)
}

async function applyDayToggle(t: Todo) {
  if (dayToggling.value.has(t.id)) return
  dayToggling.value = new Set(dayToggling.value).add(t.id)
  try {
    await applyToggleTodo(t)
  } catch {
    showToast('待办状态没能保存，请重试')
  } finally {
    const next = new Set(dayToggling.value)
    next.delete(t.id)
    dayToggling.value = next
  }
}

/** 日历格子里日期徽标的逾期判定（行内的徽标由 TodoRow 自己算） */
function badgeOf(t: Todo) {
  return t.done ? null : dueBadge(t, today.value)
}

// ---- 日历拖拽改期 ----
// 指针实现而非 HTML5 DnD：Tauri 主窗口的原生拖放拦截与 WebView 内 HTML5 拖拽互斥
// （dragstart 后收不到 dragover/drop），与卡片组内拖拽同一口径。
// 语义：把**实际条目**拖到某天 → 截止改到该天同一时分（提醒若已设，按同一偏移平移）；
// 虚拟实例（周期规则算出的未来轮次）不是落库对象，不参与拖拽。
const dragId = ref<number | null>(null)
const dropDay = ref<string | null>(null)
/** 拖拽刚结束的短暂窗口内吞掉尾随 click，避免「拖完顺带打开编辑弹层」 */
let suppressClickUntil = 0
let chipDrag: { t: Todo; x: number; y: number; active: boolean } | null = null

function onChipPointerDown(t: Todo, e: PointerEvent) {
  if (e.button !== 0) return
  // 已完成的条目只做展示（点击进编辑），不允许拖动改期
  if (t.done) return
  chipDrag = { t, x: e.clientX, y: e.clientY, active: false }
  window.addEventListener('pointermove', onChipPointerMove)
  window.addEventListener('pointerup', onChipPointerUp)
  window.addEventListener('pointercancel', onChipPointerUp)
}

function onChipPointerMove(e: PointerEvent) {
  const d = chipDrag
  if (!d) return
  if (!d.active) {
    if (Math.hypot(e.clientX - d.x, e.clientY - d.y) < 5) return
    d.active = true
    dragId.value = d.t.id
    document.body.classList.add('todo-chip-dragging')
    document.getSelection()?.removeAllRanges()
  }
  const el = document.elementFromPoint(e.clientX, e.clientY) as HTMLElement | null
  dropDay.value = el?.closest<HTMLElement>('[data-day]')?.dataset.day ?? null
}

function onChipPointerUp() {
  window.removeEventListener('pointermove', onChipPointerMove)
  window.removeEventListener('pointerup', onChipPointerUp)
  window.removeEventListener('pointercancel', onChipPointerUp)
  const d = chipDrag
  const day = dropDay.value
  chipDrag = null
  dragId.value = null
  dropDay.value = null
  document.body.classList.remove('todo-chip-dragging')
  if (!d || !d.active) return
  suppressClickUntil = Date.now() + 350
  if (day == null || d.t.due_at == null) return
  if (isoKey(new Date(d.t.due_at)) === day) return
  run(moveToDay(d.t, day), '改期失败，请重试')
}

async function moveToDay(t: Todo, day: string) {
  const [y, m, d] = day.split('-').map(Number)
  const due = new Date(t.due_at as number)
  const deltaDays = Math.round(
    (new Date(y, m - 1, d).getTime() - startOfDay(due).getTime()) / 86_400_000,
  )
  due.setFullYear(y, m - 1, d)
  const remind = t.remind_at == null ? null : addDays(new Date(t.remind_at), deltaDays).getTime()
  await store.scheduleTodo(t.id, due.getTime(), remind)
  // 虚拟实例是按 due_at 现算的：改期后必须重算，否则虚线实例会留在旧日期直到翻月
  await loadOccurrences()
  showToast(`「${t.title}」已改到 ${m} 月 ${d} 日`)
}

function onChipClick(t: Todo) {
  if (Date.now() < suppressClickUntil) return
  openEdit(t)
}

/** 虚拟实例不是落库对象：不能拖、不能点开，给一句可执行的去处 */
function onVirtualDown(e: PointerEvent) {
  if (e.button !== 0) return
  showToast('这是周期规则算出的未来实例，请到编辑弹层改周期规则')
}
</script>

<template>
  <section ref="rootRef" class="todo-view">
    <div class="tv-body" :class="{ narrow }">
      <!-- 列表卡：视图头 + 双维工具栏 + 列表（与速记视图一致，内容全部落在卡片里）；
           左栏槽位：列表 / 四象限 共用（Q7-E 定案），宽窗的「日历」形态即现状双栏（右卡恒显） -->
      <section v-show="mode === 'list' || (!narrow && mode === 'calendar')" class="card tv-list">
        <header class="tv-head">
          <div class="tv-title">
            <ListTodo :size="16" :stroke-width="2" />
            <h2>待办</h2>
          </div>
          <span class="tv-spacer"></span>
          <button
            type="button"
            class="tv-ghost"
            :disabled="!canExport || exporting"
            title="导出待办：可选内容（未完成 / 已完成 / 全部）、年月与格式（Markdown / Excel）"
            @click="openExport"
          >
            <Download :size="13" :stroke-width="2" />导出
          </button>
          <button
            type="button"
            class="tv-ghost tv-overdue"
            :disabled="!overdueTodos.length"
            title="把所有已过截止的未完成待办标记为完成"
            @click="askCompleteOverdue"
          >
            <CheckCheck :size="13" :stroke-width="2" />一键完成逾期
            <span v-if="overdueTodos.length" class="cnt">{{ overdueTodos.length }}</span>
          </button>
          <button type="button" class="tv-primary" @click="openNew()">
            <Plus :size="14" :stroke-width="2.2" />新建待办
          </button>
        </header>

        <!-- 双维工具栏：范围（筛选）× 展示形态（列表/日历） -->
        <div class="tv-toolbar">
          <div class="tv-seg">
            <button
              v-for="h in HORIZONS"
              :key="h.key"
              type="button"
              :class="{ on: horizon === h.key }"
              @click="horizon = h.key"
            >
              {{ h.label }} <span class="cnt">{{ horizonCounts.get(h.key) ?? 0 }}</span>
            </button>
          </div>
          <span class="tv-spacer"></span>
          <!-- 完成状态：单按钮下拉（默认 / 未完成 / 已完成），不再做三连按钮 -->
          <AppSelect
            fit-options
            class="tv-status-select"
            compact
            :model-value="doneFilter"
            :options="DONE_FILTER_OPTIONS"
            aria-label="待办完成状态"
            @update:model-value="onDoneFilterChange"
          />
          <!-- 左槽形态段选（宽窄窗都显示）：宽窗 = 列表/四象限二选一（右栏日历恒定）；
              窄窗单栏 = 列表/日历/四象限三选一 -->
          <div class="tv-seg">
            <button type="button" :class="{ on: mode === 'list' }" @click="mode = 'list'">列表</button>
            <button v-if="narrow" type="button" :class="{ on: mode === 'calendar' }" @click="mode = 'calendar'">日历</button>
            <button type="button" :class="{ on: mode === 'quadrant' }" @click="mode = 'quadrant'">四象限</button>
          </div>
        </div>

        <!-- 标签筛选行：紧贴时间范围下面（2026-10-15 反馈「挪到时间下面」）。标签是
             第二个筛选维度，跟范围切换放同一列才像个过滤器；行尾的「清除」只在
             筛选激活时出现 -->
        <div v-if="allTags.length" class="tv-tagbar">
          <button
            v-for="tag in allTags"
            :key="tag.id"
            type="button"
            class="tv-tagchip"
            :class="{ on: tagFilter.includes(tag.id) }"
            :title="`点击按「${tag.name}」筛选待办（再点取消）`"
            @click="toggleTagFilter(tag.id)"
          >
            <i class="dot" :style="{ background: tag.color || 'var(--brand-500)' }"></i>{{ tag.name }}
            <span class="cnt">{{ tagCounts.get(tag.id) ?? 0 }}</span>
            <span class="x" title="删除该标签" @click.stop="removingTag = tag"><X :size="10" :stroke-width="2.5" /></span>
          </button>
          <button
            v-if="tagFilter.length"
            type="button"
            class="tv-tagclear"
            title="清除标签筛选"
            @click="tagFilter = []"
          >
            清除
          </button>
        </div>

        <!-- data-todo-list：子待办拖到本容器内的空白处 = 升为顶级（TodoRow 升挂落点判定范围） -->
        <div ref="bodyRef" class="tv-scroll" data-todo-list>
          <p v-if="!visible.length" class="tv-empty">{{ emptyText }}</p>
          <template v-for="section in listSections" :key="section.key">
            <div v-if="section.divider" class="tv-done-divider" role="separator">
              <span>{{ section.divider }}</span>
            </div>
            <div
              v-for="g in section.groups"
              :key="section.key + ':' + g.label"
              class="tv-group"
              :data-group="g.label"
            >
              <div
                class="tv-group-h"
                :class="{ pinned: g.label === '置顶', overdue: g.label === '逾期' }"
              >
                <span>{{ g.label }}</span>
                <span class="cnt">{{ g.items.length }}</span>
                <span class="line"></span>
              </div>
              <!-- 行渲染复用 TodoRow（与卡片/浮窗同一份）：优先级圆点、标签、周期徽标、
                   子待办、行内编辑、删除+撤销、组内拖拽排序全在组件内，视图只提供宿主能力 -->
              <TodoRow v-for="t in g.items" :key="t.id" :todo="t" />
            </div>
          </template>
          <!-- 组内拖拽的插入指示线（由 useTodoDrag 定位） -->
          <div v-if="dragLineTop != null" class="tv-drag-line" :style="{ top: dragLineTop + 'px' }" />
        </div>
      </section>

      <!-- 四象限（左槽紧凑矩阵）：勾选走 applyToggleTodo 同语义、圆点点击循环、双击开编辑弹层、
           指针拖拽跨象限改归置；子待办以缩进行随父参与（可单独拖拽/勾选） -->
      <section v-show="mode === 'quadrant'" class="card tv-quad">
        <!-- 视图头/工具栏/标签行与列表卡同构：读写同一份状态（horizon/doneFilter/tagFilter/...），
             仅模板重复——用户要求四象限上方保留这一块（2026-11-29）。状态筛选在象限里
             同样生效（quadrantGroups 取自 visible，同一筛选口径） -->
        <header class="tv-head">
          <div class="tv-title">
            <ListTodo :size="16" :stroke-width="2" />
            <h2>待办</h2>
          </div>
          <span class="tv-spacer"></span>
          <button
            type="button"
            class="tv-ghost"
            :disabled="!canExport || exporting"
            title="导出待办：可选内容（未完成 / 已完成 / 全部）、年月与格式（Markdown / Excel）"
            @click="openExport"
          >
            <Download :size="13" :stroke-width="2" />导出
          </button>
          <button
            type="button"
            class="tv-ghost tv-overdue"
            :disabled="!overdueTodos.length"
            title="把所有已过截止的未完成待办标记为完成"
            @click="askCompleteOverdue"
          >
            <CheckCheck :size="13" :stroke-width="2" />一键完成逾期
            <span v-if="overdueTodos.length" class="cnt">{{ overdueTodos.length }}</span>
          </button>
          <button type="button" class="tv-primary" @click="openNew()">
            <Plus :size="14" :stroke-width="2.2" />新建待办
          </button>
        </header>

        <!-- 双维工具栏：范围（筛选）× 展示形态（列表/日历） -->
        <div class="tv-toolbar">
          <div class="tv-seg">
            <button
              v-for="h in HORIZONS"
              :key="h.key"
              type="button"
              :class="{ on: horizon === h.key }"
              @click="horizon = h.key"
            >
              {{ h.label }} <span class="cnt">{{ horizonCounts.get(h.key) ?? 0 }}</span>
            </button>
          </div>
          <span class="tv-spacer"></span>
          <!-- 完成状态：单按钮下拉（默认 / 未完成 / 已完成），与列表卡同一控件 -->
          <AppSelect
            fit-options
            class="tv-status-select"
            compact
            :model-value="doneFilter"
            :options="DONE_FILTER_OPTIONS"
            aria-label="待办完成状态"
            @update:model-value="onDoneFilterChange"
          />
          <!-- 左槽形态段选（宽窄窗都显示）：宽窗 = 列表/四象限二选一（右栏日历恒定）；
              窄窗单栏 = 列表/日历/四象限三选一 -->
          <div class="tv-seg">
            <button type="button" :class="{ on: mode === 'list' }" @click="mode = 'list'">列表</button>
            <button v-if="narrow" type="button" :class="{ on: mode === 'calendar' }" @click="mode = 'calendar'">日历</button>
            <button type="button" :class="{ on: mode === 'quadrant' }" @click="mode = 'quadrant'">四象限</button>
          </div>
        </div>

        <!-- 标签筛选行：紧贴时间范围下面（2026-10-15 反馈「挪到时间下面」）。标签是
             第二个筛选维度，跟范围切换放同一列才像个过滤器；行尾的「清除」只在
             筛选激活时出现 -->
        <div v-if="allTags.length" class="tv-tagbar">
          <button
            v-for="tag in allTags"
            :key="tag.id"
            type="button"
            class="tv-tagchip"
            :class="{ on: tagFilter.includes(tag.id) }"
            :title="`点击按「${tag.name}」筛选待办（再点取消）`"
            @click="toggleTagFilter(tag.id)"
          >
            <i class="dot" :style="{ background: tag.color || 'var(--brand-500)' }"></i>{{ tag.name }}
            <span class="cnt">{{ tagCounts.get(tag.id) ?? 0 }}</span>
            <span class="x" title="删除该标签" @click.stop="removingTag = tag"><X :size="10" :stroke-width="2.5" /></span>
          </button>
          <button
            v-if="tagFilter.length"
            type="button"
            class="tv-tagclear"
            title="清除标签筛选"
            @click="tagFilter = []"
          >
            清除
          </button>
        </div>

        <div ref="quadBoardRef" class="tq-grid">
          <div
            v-for="g in quadrantGroups"
            :key="g.q"
            class="tq-cell"
            :class="{ 'drag-over': quadHover === g.q }"
            :data-quad="g.q"
          >
            <div class="tq-h">
              <i class="tq-dot" :style="{ background: quadBg(g.q) }"></i>
              <span class="tq-name" :title="g.cap">{{ g.name }}</span>
              <span class="tq-cnt">{{ g.items.length }}</span>
              <span class="tq-line"></span>
            </div>
            <div class="tq-rows">
              <div v-if="!g.items.length" class="tq-empty">
                {{ tagFilter.length ? '没有符合筛选的待办' : '这一格空着——把别的待办拖进来，或点圆点循环到这' }}
              </div>
              <template v-for="t in g.items" :key="t.id">
                <div
                  class="tq-row"
                  :class="{ dragging: quadDragId === t.id, done: t.done }"
                  @pointerdown="onQuadRowPointerdown(t, $event)"
                >
                  <button
                    class="tq-check"
                    type="button"
                    :title="t.done ? '取消完成' : '标记完成'"
                    :aria-label="t.done ? '取消完成' : '标记完成'"
                    @click.stop="toggleQuadTodo(t)"
                  >
                    <Check :size="10" :stroke-width="2.6" />
                  </button>
                  <button
                    class="tq-pri"
                    type="button"
                    :style="{ background: quadBg(t.quadrant) }"
                    :title="`象限：${quadName(t.quadrant)}，点击切换`"
                    @click.stop="cycleQuadQuadrant(t)"
                  ></button>
                  <span class="tq-label" :title="t.description.trim() || t.title" @dblclick="openEdit(t)">{{ t.title }}</span>
                  <span v-if="dueBadge(t, today)" class="tq-badge" :class="dueBadge(t, today)!.kind">
                    {{ dueBadge(t, today)!.text }}
                  </span>
                  <span v-if="kidsDoneCount(t.id)" class="tq-subcnt" title="子待办完成进度">
                    {{ kidsDoneCount(t.id) }}
                  </span>
                  <!-- 子待办缩进行：随父参与象限（可单独勾选/拖拽），有日期的显示日期徽标 -->
                  <div v-if="kidsOf.get(t.id)?.length" class="tq-subs">
                    <div
                      v-for="k in kidsOf.get(t.id)"
                      :key="k.id"
                      class="tq-row sub"
                      :class="{ dragging: quadDragId === k.id, done: k.done }"
                      @pointerdown="onQuadRowPointerdown(k, $event)"
                    >
                      <button
                        class="tq-check sub"
                        type="button"
                        :title="k.done ? '取消完成' : '标记完成'"
                        @click.stop="toggleQuadTodo(k)"
                      >
                        <Check v-if="k.done" :size="8" :stroke-width="3" />
                      </button>
                      <button
                        class="tq-pri"
                        type="button"
                        :style="{ background: quadBg(k.quadrant) }"
                        :title="`象限：${quadName(k.quadrant)}，点击切换`"
                        @click.stop="cycleQuadQuadrant(k)"
                      ></button>
                      <span class="tq-label" @dblclick="openEdit(k)">{{ k.title }}</span>
                      <span v-if="!k.done && dueBadge(k, today)" class="tq-badge" :class="dueBadge(k, today)!.kind">
                        {{ dueBadge(k, today)!.text }}
                      </span>
                    </div>
                  </div>
                </div>
              </template>
            </div>
            <div v-if="quadHover === g.q" class="tq-drop-hint">松手归入本象限</div>
          </div>
        </div>
        <div class="tq-legend">
          <span v-for="m in QUADRANT_META" :key="m.q" class="tq-lg">
            <i :style="{ background: quadBg(m.q) }"></i>{{ m.name.replace(' · ', '') }}
          </span>
          <span class="tq-tip">圆点点击循环 · 拖拽跨象限 · 双击编辑</span>
        </div>
      </section>

      <!-- 日历卡 -->
      <section v-show="!narrow || mode === 'calendar'" class="card tv-cal">
        <div class="tv-cal-h">
          <button type="button" class="tv-icon" aria-label="上一页" @click="shift(-1)">
            <ChevronLeft :size="14" :stroke-width="2" />
          </button>
          <span class="tv-cal-title">{{ calUnit === 'month' ? monthLabel : weekLabel }}</span>
          <button type="button" class="tv-icon" aria-label="下一页" @click="shift(1)">
            <ChevronRight :size="14" :stroke-width="2" />
          </button>
          <button type="button" class="tv-ghost" @click="goToday">今天</button>
          <span class="tv-spacer"></span>
          <div class="tv-seg">
            <button type="button" :class="{ on: calUnit === 'month' }" @click="calUnit = 'month'">月</button>
            <button type="button" :class="{ on: calUnit === 'week' }" @click="calUnit = 'week'">周</button>
          </div>
        </div>

        <div class="tv-legend">
          <span><i class="swatch solid"></i>未完成条目（拖到其他日期可改期）</span>
          <span><i class="swatch dashed"></i>周期规则算出的虚拟实例（不落库，不能拖）</span>
          <span><i class="swatch late"></i>逾期</span>
          <span><i class="swatch done"></i>✓ 已完成（无截止的落完成日）</span>
        </div>

        <div v-if="calUnit === 'month'" class="tv-grid">
          <div v-for="d in ['一', '二', '三', '四', '五', '六', '日']" :key="d" class="tv-dow">{{ d }}</div>
          <div
            v-for="c in cells"
            :key="c.key"
            class="tv-cell"
            :class="{ out: c.out, today: c.today, 'has-overdue': overdueByDay.has(c.key), 'drop-on': dropDay === c.key, sel: selectedDay === c.key }"
            :data-day="c.key"
            @click="selectedDay = c.key"
            @dblclick="openNew(new Date(`${c.key}T23:59:00`).getTime())"
          >
            <div class="tv-dayrow">
              <span class="tv-day">{{ c.day }}</span>
              <span v-if="calLabels.labels.get(c.key)" class="tv-lunar" :class="{ fest: calLabels.fests.has(c.key) }">{{ calLabels.labels.get(c.key) }}</span>
            </div>
            <div class="tv-chips">
              <button
                v-for="t in chipsOf(c.key).real"
                :key="'r' + t.id"
                type="button"
                class="tv-chip real"
                :class="{ done: t.done, late: badgeOf(t)?.kind === 'over', dragging: dragId === t.id }"
                :title="t.done ? `${t.title}（${doneMetaLabel(t, today)}）` : `${t.title}（拖动到其他日期可改期）`"
                @pointerdown="onChipPointerDown(t, $event)"
                @click="onChipClick(t)"
                @dblclick.stop
              >
                <Check v-if="t.done" class="tv-chip-check" :size="9" :stroke-width="3" aria-hidden="true" />
                <span class="tv-chip-title">{{ t.title }}</span>
              </button>
              <span
                v-for="o in chipsOf(c.key).virtual"
                :key="'v' + o.todo_id + o.at_ms"
                class="tv-chip virtual"
                :title="`${titleOf.get(o.todo_id) ?? '周期待办'}（周期规则算出的未来实例，不能拖动）`"
                @pointerdown="onVirtualDown"
              >
                <span class="tv-chip-title">{{ titleOf.get(o.todo_id) ?? '周期待办' }}</span>
              </span>
              <!-- 折叠尾巴：只提示数量，点击落到格子上选中当天，完整清单看下方明细 -->
              <span
                v-if="chipsOf(c.key).extra > 0"
                class="tv-chip more"
                :title="`还有 ${chipsOf(c.key).extra} 条没展示，点格子看当天全部待办`"
              >
                …+{{ chipsOf(c.key).extra }}
              </span>
            </div>
          </div>
        </div>

        <div v-else class="tv-week">
          <div
            v-for="c in weekCells"
            :key="c.key"
            class="tv-weekcol"
            :class="{ today: isoKey(c.date) === isoKey(today), 'drop-on': dropDay === c.key, sel: selectedDay === c.key }"
            :data-day="c.key"
            @click="selectedDay = c.key"
          >
            <div class="tv-weekhead">{{ c.date.getMonth() + 1 }}/{{ c.date.getDate() }} 周{{ ['一', '二', '三', '四', '五', '六', '日'][(c.date.getDay() + 6) % 7] }}<span v-if="calLabels.labels.get(c.key)" class="tv-lunar" :class="{ fest: calLabels.fests.has(c.key) }">{{ calLabels.labels.get(c.key) }}</span></div>
            <div class="tv-chips">
              <button
                v-for="t in chipsOf(c.key).real"
                :key="'r' + t.id"
                type="button"
                class="tv-chip real"
                :class="{ done: t.done, late: badgeOf(t)?.kind === 'over', dragging: dragId === t.id }"
                :title="t.done ? `${t.title}（${doneMetaLabel(t, today)}）` : `${t.title}（拖动到其他日期可改期）`"
                @pointerdown="onChipPointerDown(t, $event)"
                @click="onChipClick(t)"
                @dblclick.stop
              >
                <Check v-if="t.done" class="tv-chip-check" :size="9" :stroke-width="3" aria-hidden="true" />
                <span class="tv-chip-title">{{ t.title }}</span>
                <i v-if="t.due_at" class="time">{{ fmtHM(t.due_at) }}</i>
              </button>
              <span
                v-for="o in chipsOf(c.key).virtual"
                :key="'v' + o.todo_id + o.at_ms"
                class="tv-chip virtual"
                :title="`${titleOf.get(o.todo_id) ?? '周期待办'}（周期规则算出的未来实例，不能拖动）`"
                @pointerdown="onVirtualDown"
              >
                <span class="tv-chip-title">{{ titleOf.get(o.todo_id) ?? '周期待办' }}</span>
              </span>
              <span
                v-if="chipsOf(c.key).extra > 0"
                class="tv-chip more"
                :title="`还有 ${chipsOf(c.key).extra} 条没展示，点格子看当天全部待办`"
              >
                …+{{ chipsOf(c.key).extra }}
              </span>
            </div>
          </div>
        </div>

        <!-- 选中那天的待办明细：点日历格子后显示在日历下方（未完成在前、已完成在后） -->
        <div class="tv-dayview">
          <div class="tv-dayview-h">
            <span class="tv-dayview-date">{{ selectedDayLabel }}</span>
            <span v-if="selectedDayCal" class="tv-dayview-lunar">{{ selectedDayCal }}</span>
            <span class="cnt">{{ selectedTodos.length }}</span>
            <span class="tv-spacer"></span>
            <button
              type="button"
              class="tv-ghost"
              @click="openNew(new Date(`${selectedDay}T23:59:00`).getTime())"
            >加待办</button>
            <button
              type="button"
              class="tv-ghost"
              :class="{ on: diaryOpen }"
              :title="`记一条 ${selectedDayLabel} 的日记到速记「日记」文件夹`"
              @click="toggleDiary"
            >加日记</button>
          </div>
          <!-- 日记内联输入：回车保存可连记，Shift+Enter 换行，Esc/× 收起；收起保留草稿 -->
          <div v-if="diaryOpen" class="tv-diary-row">
            <textarea
              ref="diaryInputEl"
              v-model="diaryDraft"
              class="tv-diary-input"
              :placeholder="`记点什么，回车存入速记「日记」· ${diaryTitleOfSelectedDay()}（Shift+Enter 换行）`"
              rows="1"
              spellcheck="false"
              @keydown="onDiaryKeydown"
            ></textarea>
            <button
              type="button"
              class="tv-diary-close"
              title="收起"
              aria-label="收起日记输入"
              @mousedown.prevent
              @click="diaryOpen = false"
            >
              <X :size="12" :stroke-width="2.4" />
            </button>
          </div>
          <p v-if="!selectedTodos.length && !diaryOpen" class="tv-dayview-empty">这天没有待办</p>
          <div v-else class="tv-dayview-list">
            <template v-if="selectedDayParts.undone.length">
              <p class="tv-dv-sub">
                未完成 <span class="cnt">{{ selectedDayParts.undone.length }}</span>
              </p>
              <!-- 前方圆点 = 完成开关，右侧标题/时间 = 打开编辑：两个动作各有各的命中区，
                   别再整行一键（整行点开编辑会把「勾掉」这件事挡死，用户报的就是这个）。
                   父行下紧跟其子待办（depth=1 缩进一档）；父不在当天时子行带归属标注 -->
              <div
                v-for="row in selectedDayParts.undone"
                :key="row.todo.id"
                class="tv-dayview-row"
                :class="{ 'is-sub': row.depth > 0 }"
              >
                <button
                  type="button"
                  class="tv-dv-check"
                  :disabled="dayToggling.has(row.todo.id)"
                  :title="`完成「${row.todo.title}」`"
                  :aria-label="`完成「${row.todo.title}」`"
                  @click="toggleDayTodo(row.todo)"
                ></button>
                <button type="button" class="tv-dv-open" :title="row.todo.title" @click="openEdit(row.todo)">
                  <span class="tv-dv-title">{{ row.todo.title }}</span>
                  <!-- 子待办且父不在本段：标出归属，别让缩进行看起来像无主的顶级条目 -->
                  <span v-if="row.parentTitle" class="tv-dv-parent" :title="`归属：${row.parentTitle}`">
                    <CornerDownRight :size="9" :stroke-width="2.4" aria-hidden="true" />
                    <span class="tv-dv-parent-name">{{ row.parentTitle }}</span>
                  </span>
                  <span class="tv-dv-time">{{ row.todo.due_at ? fmtHM(row.todo.due_at) : '' }}</span>
                </button>
                <!-- 悬浮删除：与左列表 TodoRow 同一套删除语义（级联删子 + toast 撤销），无二次确认 -->
                <button
                  type="button"
                  class="tv-dv-del"
                  :title="kidsOf.get(row.todo.id)?.length ? '删除（级联删除子待办）' : '删除'"
                  :aria-label="kidsOf.get(row.todo.id)?.length ? `删除「${row.todo.title}」及其子待办` : `删除「${row.todo.title}」`"
                  @click="removeTodo(row.todo)"
                >
                  <Trash2 :size="12" :stroke-width="2" />
                </button>
              </div>
            </template>
            <template v-if="selectedDayParts.done.length">
              <p class="tv-dv-sub">
                已完成 <span class="cnt">{{ selectedDayParts.done.length }}</span>
              </p>
              <div
                v-for="row in selectedDayParts.done"
                :key="row.todo.id"
                class="tv-dayview-row done"
                :class="{ 'is-sub': row.depth > 0 }"
              >
                <button
                  type="button"
                  class="tv-dv-check on"
                  :disabled="dayToggling.has(row.todo.id)"
                  :title="`取消完成「${row.todo.title}」`"
                  :aria-label="`取消完成「${row.todo.title}」`"
                  @click="toggleDayTodo(row.todo)"
                >
                  <Check :size="11" :stroke-width="3" />
                </button>
                <button
                  type="button"
                  class="tv-dv-open"
                  :title="`${row.todo.title}（${doneMetaLabel(row.todo, today)}）`"
                  @click="openEdit(row.todo)"
                >
                  <span class="tv-dv-title">{{ row.todo.title }}</span>
                  <span v-if="row.parentTitle" class="tv-dv-parent" :title="`归属：${row.parentTitle}`">
                    <CornerDownRight :size="9" :stroke-width="2.4" aria-hidden="true" />
                    <span class="tv-dv-parent-name">{{ row.parentTitle }}</span>
                  </span>
                  <span class="tv-dv-time">{{ doneRowTime(row.todo) }}</span>
                </button>
                <button
                  type="button"
                  class="tv-dv-del"
                  :title="kidsOf.get(row.todo.id)?.length ? '删除（级联删除子待办）' : '删除'"
                  :aria-label="kidsOf.get(row.todo.id)?.length ? `删除「${row.todo.title}」及其子待办` : `删除「${row.todo.title}」`"
                  @click="removeTodo(row.todo)"
                >
                  <Trash2 :size="12" :stroke-width="2" />
                </button>
              </div>
            </template>
          </div>
        </div>
      </section>
    </div>

    <TodoEditDialog
      :visible="editingOpen"
      :todo="editing"
      :preset-due-ms="presetDue"
      @close="editingOpen = false"
      @saved="loadOccurrences"
    />

    <ConfirmDialog
      :visible="rowConfirm != null"
      title="还有子待办未完成"
      :message="`「${rowConfirm?.todo.title ?? ''}」下还有 ${rowConfirm?.kids ?? 0} 条子待办未完成，是否确认完成？`"
      hint="确认后会一并勾选这些子待办；取消则本条待办保持未完成。"
      confirm-text="确认并勾选子项"
      @confirm="onRowConfirm"
      @cancel="rowConfirm = null"
    />

    <ConfirmDialog
      :visible="removingTag != null"
      title="删除标签"
      :message="`「${removingTag?.name ?? ''}」会从所有待办上摘掉，标签本身也会删除。`"
      hint="这个操作不能撤销。"
      tone="danger"
      confirm-text="删除标签"
      @confirm="confirmRemoveTag"
      @cancel="removingTag = null"
    />

    <!-- 一键完成逾期：批量改状态先确认，改完后「逾期」分组随 store 更新自动消退 -->
    <ConfirmDialog
      :visible="overdueConfirm"
      title="一键完成逾期待办"
      :message="overdueConfirmMessage"
      confirm-text="全部完成"
      @confirm="completeOverdue"
      @cancel="overdueConfirm = false"
    />

    <!-- 导出选项弹窗（内容 × 年月 × 格式 + 仅当前列表范围）：选项对象由这里持有，
         exportPlan 据此实时算命中条数回传，导出动作也在这里执行 -->
    <TodoExportDialog
      v-model:options="exportOpts"
      :visible="exportAsk"
      :busy="exporting"
      :month-options="exportMonthOptions"
      :count="exportPlan.total"
      :has-view-scope="exportViewScope.active"
      :view-scope-label="exportViewScope.label"
      @confirm="doExport"
      @cancel="closeExportAsk"
    />
  </section>
</template>

<style scoped>
.todo-view {
  height: 100%;
  min-height: 0;
  display: flex;
  flex-direction: column;
  /* 与速记视图（.view-notes）同一套外边距，卡片贴齐内容区 */
  padding: 0 20px 20px 0;
  overflow: hidden;
}
.tv-head {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-wrap: wrap;
}
.tv-title {
  display: flex;
  align-items: center;
  gap: 7px;
  color: var(--text-1);
}
.tv-title h2 {
  margin: 0;
  font-size: 0.95rem;
  font-weight: 700;
}
.tv-spacer {
  flex: 1;
}
.tv-tags {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}
.tv-tagchip {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 2px 8px;
  font-size: 0.7rem;
  border: 1px solid var(--border-soft);
  border-radius: var(--radius-pill);
  background: var(--bg-card-soft);
  color: var(--text-3);
  cursor: pointer;
}
.tv-tagchip.on {
  border-color: var(--brand-500);
  color: var(--text-1);
  font-weight: 600;
}
/* chip 上的待办计数：弱化展示，激活态跟着主色走。
   自居中 flex 药丸 + line-height 1：小字号计数与 CJK 标签名行盒度量不同，
   用行高撑盒会让数字视觉上偏高——药丸自身对称包住数字，再由 chip 的
   align-items: center 对齐标签名 */
.tv-tagchip .cnt {
  display: inline-flex;
  align-items: center;
  font-size: 0.62rem;
  font-weight: 600;
  color: var(--text-4);
  background: var(--bg-page);
  border-radius: var(--radius-pill);
  padding: 2px 5px;
  line-height: 1;
}
.tv-tagchip.on .cnt {
  color: var(--brand-500);
}
/* 标签筛选行：时间范围下面一行 chips；「清除」弱化为文字按钮，仅筛选激活时出现 */
.tv-tagbar {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
  /* 水平不加额外内边距：与上方工具栏「今天」按钮同一条 12px 卡片内边距线对齐 */
  padding: 2px 0 10px;
}
.tv-tagclear {
  border: none;
  background: transparent;
  padding: 3px 8px;
  font-size: 0.72rem;
  color: var(--brand-500);
  cursor: pointer;
  border-radius: var(--radius-pill);
}
.tv-tagclear:hover {
  background: var(--brand-50);
}
.tv-tagchip .x {
  display: inline-flex;
  opacity: 0;
  color: var(--text-4);
}
.tv-tagchip:hover .x {
  opacity: 1;
}
.dot {
  width: 7px;
  height: 7px;
  border-radius: 50%;
  flex-shrink: 0;
}
.tv-primary {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 6px 13px;
  font-size: 0.78rem;
  font-weight: 600;
  color: #fff;
  background: var(--brand-500);
  border: none;
  border-radius: var(--radius-md);
  cursor: pointer;
}
/* 头部动作排三键同高（2026-11-29 反馈「新建待办比左边两个高」）：ghost = 4px 垂直内边距
   + 1px 边框自然高 ~24px，primary 原 6px 垂直内边距无框撑到 ~26px。固定 24px、垂直内边距
   归零靠 inline-flex 居中；宽度略收（13→11px），仍是主操作稍宽于 ghost */
.tv-head .tv-ghost,
.tv-head .tv-primary {
  height: 24px;
  padding-top: 0;
  padding-bottom: 0;
}
.tv-head .tv-primary {
  padding-left: 11px;
  padding-right: 11px;
}
.tv-toolbar {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}
/* 完成状态下拉：沿用工具栏 ghost 按钮的尺寸语言（AppSelect compact 默认更小一号） */
.tv-toolbar :deep(.tv-status-select) {
  padding: 4px 8px;
  gap: 4px;
  font-size: 0.72rem;
}
.tv-toolbar :deep(.tv-status-select .app-select-chevron) {
  width: 12px;
  height: 12px;
}
.tv-seg {
  display: inline-flex;
  border: 1px solid var(--border-soft);
  border-radius: var(--radius-md);
  overflow: hidden;
}
.tv-seg button {
  padding: 4px 11px;
  font-size: 0.72rem;
  border: none;
  background: transparent;
  color: var(--text-3);
  cursor: pointer;
}
.tv-seg button.on {
  background: var(--brand-500);
  color: #fff;
  font-weight: 600;
}
/* 范围档计数（与标签 chip 的 .cnt 同语言）：筛选生效的即时反馈 */
.tv-seg button .cnt {
  margin-left: 3px;
  font-weight: 400;
  opacity: 0.62;
}
.tv-ghost {
  /* 图标 + 文字同行：Tailwind preflight 把 svg 设为 block，无 flex 的按钮里
     图标会单独占一行（导出按钮曾因此图标在上、文字在下） */
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 4px 10px;
  font-size: 0.72rem;
  border: 1px solid var(--border-soft);
  border-radius: var(--radius-md);
  background: transparent;
  color: var(--text-3);
  cursor: pointer;
}
.tv-ghost.on {
  color: var(--text-1);
  border-color: var(--border-strong);
}
/* 一键完成逾期：图标 + 文案 + 计数同行；无逾期时置灰不可点 */
.tv-overdue {
  display: inline-flex;
  align-items: center;
  gap: 5px;
}
.tv-overdue .cnt {
  font-weight: 400;
  opacity: 0.62;
}
.tv-overdue:disabled {
  opacity: 0.45;
  cursor: default;
}
/* 导出按钮：图标 + 文案同行（与 tv-overdue 同排版） */
.tv-export {
  display: inline-flex;
  align-items: center;
  gap: 5px;
}
/* ghost 按钮通用置灰：无可导出内容 / 导出中（tv-overdue 的专属规则同理） */
.tv-ghost:disabled {
  opacity: 0.45;
  cursor: default;
}
.tv-body {
  flex: 1;
  min-height: 0;
  display: flex;
  gap: 14px;
}
.tv-body.narrow {
  flex-direction: column;
}
/* 卡片布局：两张卡（列表 / 日历）与速记视图一致，内容全部落在卡片里。
   .card 提供毛玻璃底/描边/圆角/阴影，这里只负责内部排版与滚动。 */
.tv-list,
.tv-cal {
  flex: 1;
  min-width: 0;
  min-height: 0;
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 12px;
}
/* 左列表整卡滚动照旧；右卡自身不滚——点格子后上下滚动只滚「当天明细」清单，
   不把上面的整个日历带起来（反馈：看当天待办时日历跟着滚走了） */
.tv-list {
  overflow: auto;
}
.tv-cal {
  overflow: hidden;
}
.tv-body:not(.narrow) .tv-list {
  flex: 0 0 40%;
}
.tv-body:not(.narrow) .tv-quad {
  flex: 0 0 40%;
}
/* 列表内容区：头部与工具栏固定，只有分组列表滚动 */
.tv-scroll {
  flex: 1;
  min-height: 0;
  overflow: auto;
  /* 组内拖拽的插入指示线以它为定位基准 */
  position: relative;
}
/* 组内拖拽插入线（绝对定位于 .tv-scroll，随内容滚动）：与卡片 .todo-drag-line 同一套观感 */
.tv-drag-line {
  position: absolute;
  left: 6px;
  right: 6px;
  height: 2px;
  border-radius: 1px;
  background: var(--brand-500);
  box-shadow: 0 0 6px var(--brand-glow);
  pointer-events: none;
  z-index: 5;
}
.tv-drag-line::before {
  content: '';
  position: absolute;
  left: -1px;
  top: -2px;
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: var(--brand-500);
}
.tv-empty {
  margin: 12px 0;
  font-size: 0.76rem;
  color: var(--text-4);
  text-align: center;
}
/* 默认态「未完成 + 已完成」之间的分隔：两侧细线 + 居中「已完成」标签 */
.tv-done-divider {
  display: flex;
  align-items: center;
  gap: 8px;
  margin: 12px 2px 9px;
  font-size: 0.7rem;
  font-weight: 600;
  color: var(--text-3);
  letter-spacing: 0.03em;
}
.tv-done-divider::before,
.tv-done-divider::after {
  content: '';
  flex: 1;
  height: 1px;
  background: var(--border-soft);
}
.tv-group {
  margin-bottom: 10px;
}
.tv-group-h {
  display: flex;
  align-items: center;
  gap: 7px;
  padding: 3px 2px 5px;
  font-size: 0.7rem;
  font-weight: 700;
  letter-spacing: 0.03em;
  color: var(--text-3);
}
.tv-group-h.pinned {
  color: var(--brand-500);
}
.tv-group-h.overdue {
  color: var(--c-red-ink);
}
.tv-group-h .cnt {
  color: var(--text-4);
}
.tv-group-h .line {
  flex: 1;
  height: 1px;
  background: var(--border-soft);
}
/* 行渲染全部在 TodoRow 里（.todo-* 命名空间），此处只保留本视图自身的样式 */
.tv-icon {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 24px;
  height: 24px;
  border: none;
  border-radius: var(--radius-sm);
  background: transparent;
  color: var(--text-3);
  cursor: pointer;
}
.tv-icon:hover {
  background: var(--bg-card-soft);
  color: var(--text-1);
}
.tv-cal {
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.tv-cal-h {
  display: flex;
  align-items: center;
  gap: 7px;
}
.tv-cal-title {
  font-size: 0.8rem;
  font-weight: 700;
  color: var(--text-1);
}
.tv-legend {
  display: flex;
  align-items: center;
  gap: 14px;
  flex-wrap: wrap;
  font-size: 0.66rem;
  color: var(--text-4);
}
.tv-legend span {
  display: inline-flex;
  align-items: center;
  gap: 5px;
}
.swatch {
  width: 14px;
  height: 8px;
  border-radius: 3px;
  border: 1px solid var(--brand-500);
  background: var(--brand-50);
}
.swatch.dashed {
  border-style: dashed;
  background: transparent;
}
.swatch.late {
  border-color: var(--c-red-ink);
  background: var(--c-red-soft);
}
.swatch.done {
  border-color: var(--border-soft);
  background: transparent;
}
.tv-grid {
  display: grid;
  grid-template-columns: repeat(7, minmax(0, 1fr));
  gap: 4px;
}
.tv-dow {
  font-size: 0.64rem;
  font-weight: 700;
  color: var(--text-4);
  text-align: center;
}
.tv-cell {
  min-height: 74px;
  padding: 4px 5px;
  border: 1px solid var(--border-soft);
  border-radius: var(--radius-sm);
  background: var(--bg-card-solid);
  overflow: hidden;
  /* 容器：农历小字按格子实际宽度逐级缩号/隐藏（见 .tv-lunar 的 @container 阶梯） */
  container-type: inline-size;
}
.tv-cell.out {
  opacity: 0.45;
}
.tv-cell.today {
  border-color: var(--brand-500);
}
/* 含未完成逾期待办的日期：淡红底（与工作台日历卡 .tc-cell.has-overdue 同一口径，
 * 基底取本视图格子的 --bg-card-solid）。改红色比例须两处同步。
 * 用底色而非边框：与「今天 / 选中」的品牌色边框分通道，叠加不冲突。 */
.tv-cell.has-overdue {
  background: color-mix(in srgb, var(--c-red-soft) 50%, var(--bg-card-solid));
}
.tv-cell.sel,
.tv-weekcol.sel {
  border-color: var(--brand-500);
  box-shadow: inset 0 0 0 1px var(--brand-500);
}
.tv-day {
  font-size: 0.66rem;
  color: var(--text-3);
}
/* 格子顶行：日数字靠左、农历靠右（两端对齐，不贴着日数字） */
.tv-dayrow {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 4px;
}
/* 日历格顶行右侧的小字（节日 > 节气 > 农历，组合口径在 utils/lunar 的 calendarCellLabel）。
 * 格子放不下时按容器宽度逐级缩字号，实在放不下才隐藏——缩字不裁字，
 * white-space: nowrap 保证不折行挤占下方 chips 区（月/周视图共用）。 */
.tv-lunar {
  font-size: 0.6rem;
  font-weight: 400;
  color: var(--text-4);
  white-space: nowrap;
}
@container (max-width: 64px) {
  .tv-lunar {
    font-size: 0.55rem;
  }
}
@container (max-width: 52px) {
  .tv-lunar {
    font-size: 0.5rem;
  }
}
@container (max-width: 42px) {
  .tv-lunar {
    display: none;
  }
}
/* 传统节日红字（日历惯例；节气/农历保持灰） */
.tv-lunar.fest {
  color: var(--c-red-ink);
}
/* 当天明细头部的标签（节日/节气/完整农历）：头部宽度充裕，不参与上面的缩号阶梯 */
.tv-dayview-lunar {
  font-size: 0.64rem;
  font-weight: 400;
  color: var(--text-4);
}
.tv-chips {
  display: flex;
  flex-direction: column;
  gap: 2px;
  margin-top: 2px;
}
/* 折叠尾巴「…+N」：不可交互的纯提示，点击落在日历格上选中当天（完整清单看下方明细） */
.tv-chip.more {
  justify-content: center;
  background: transparent;
  border: 1px dashed var(--border-soft);
  color: var(--text-4);
  text-align: center;
  cursor: default;
}
.tv-chip {
  display: flex;
  align-items: center;
  gap: 3px;
  width: 100%;
  padding: 1px 5px;
  font-size: 0.6rem;
  text-align: left;
  border-radius: 4px;
  border: 1px solid var(--brand-500);
  background: var(--brand-50);
  color: var(--text-1);
  cursor: pointer;
  overflow: hidden;
  white-space: nowrap;
}
.tv-chip-title {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
/* 已完成的 ✓：小字号下删除线太弱，图标才是第一眼的「做完了」信号 */
.tv-chip-check {
  flex-shrink: 0;
}
.tv-chip.virtual {
  border-style: dashed;
  background: transparent;
  color: var(--text-3);
  cursor: not-allowed;
}
.tv-chip.real {
  cursor: grab;
}
.tv-chip.dragging {
  opacity: 0.45;
}
:global(body.todo-chip-dragging) {
  cursor: grabbing;
  user-select: none;
}
.tv-cell.drop-on,
.tv-weekcol.drop-on {
  border-color: var(--brand-500);
  background: var(--brand-50);
}
.tv-chip.late {
  border-color: var(--c-red-ink);
  background: var(--c-red-soft);
  color: var(--c-red-ink);
}
.tv-chip.done {
  border-color: var(--border-soft);
  background: transparent;
  color: var(--text-4);
  text-decoration: line-through;
  cursor: pointer;
}
.tv-chip.real.done {
  cursor: pointer;
}
/* 日历下方「选中那天」明细 */
.tv-dayview {
  margin-top: 4px;
  padding-top: 8px;
  border-top: 1px solid var(--border-soft);
  display: flex;
  flex-direction: column;
  gap: 4px;
  /* 占满日历下方剩余空间；日期头固定在外，只有清单自己滚 */
  flex: 1;
  min-height: 0;
}
.tv-dayview-h {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 0.72rem;
}
.tv-dayview-date {
  font-weight: 600;
  color: var(--text-1);
}
.tv-dayview-h .cnt {
  color: var(--text-4);
}
.tv-dayview-empty {
  margin: 2px 0;
  font-size: 0.72rem;
  color: var(--text-4);
}
/* 日记内联输入行：贴明细头下方展开，交互习惯与工作台日记卡一致（回车保存可连记） */
.tv-diary-row {
  display: flex;
  align-items: flex-start;
  gap: 6px;
}
.tv-diary-input {
  flex: 1;
  min-width: 0;
  border: 1px solid var(--border-soft);
  background: var(--input-bg);
  border-radius: var(--radius-md);
  resize: none;
  outline: none;
  font-size: 0.72rem;
  line-height: 1.6;
  font-family: inherit;
  color: var(--text-2);
  padding: 6px 8px;
  overflow-y: auto;
  transition: border-color 0.15s, box-shadow 0.15s, background 0.15s;
}
.tv-diary-input:focus {
  border-color: var(--brand-500);
  box-shadow: var(--shadow-focus);
  background: color-mix(in srgb, var(--input-bg) 88%, #fff);
}
.tv-diary-input::placeholder {
  color: var(--text-4);
}
.tv-diary-close {
  flex-shrink: 0;
  width: 22px;
  height: 22px;
  margin-top: 3px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  border: none;
  border-radius: var(--radius-sm);
  background: transparent;
  color: var(--text-4);
  cursor: pointer;
}
.tv-diary-close:hover {
  color: var(--text-2);
  background: var(--bg-card-soft);
}
.tv-dayview-list {
  display: flex;
  flex-direction: column;
  gap: 2px;
  /* 右卡唯一的滚动区：当天待办多时只滚这份清单 */
  flex: 1;
  min-height: 0;
  overflow-y: auto;
}
/* 行本身不是按钮：命中区一分为二——左边圆点完成/取消，右边标题区打开编辑 */
.tv-dayview-row {
  display: flex;
  align-items: center;
  gap: 7px;
  width: 100%;
  /* 右侧常驻让出删除钮的 22px 位：时间戳因此整体左移、与右边缘拉开距离，
     且 hover 显删除钮时不再把时间往左顶（旧实现靠 width 0→22 过渡挤压，时间会横向跳动） */
  padding: 4px 6px;
  padding-right: 28px;
  position: relative;
  font-size: 0.75rem;
  text-align: left;
  color: var(--text-1);
  border: 1px solid transparent;
  border-radius: var(--radius-sm);
}
.tv-dayview-row:hover {
  background: var(--bg-card-soft);
}
/* 子待办缩进行：左侧让出缩进档 + 一条竖向引导线，父子归属在视觉上连成一组
   （与 TodoRow 的子行缩进同一语言，但在明细里用引导线坐实「谁属于谁」）。
   width 必须回到 auto：父级是 flex column（默认 stretch 自动铺满），
   若沿用 width:100% 再叠 margin-left:18px，子行会超宽 18px，右侧时间戳被挤出容器裁掉 */
.tv-dayview-row.is-sub {
  width: auto;
  margin-left: 18px;
  padding-left: 8px;
  position: relative;
}
.tv-dayview-row.is-sub::before {
  content: '';
  position: absolute;
  left: -7px;
  top: 0;
  bottom: 50%;
  width: 6px;
  border-left: 1px solid var(--border-strong);
  border-bottom: 1px solid var(--border-strong);
  border-bottom-left-radius: 4px;
  opacity: 0.45;
  pointer-events: none;
}
.tv-dayview-row.is-sub .tv-dv-check {
  width: 15px;
  height: 15px;
}
.tv-dayview-row.is-sub .tv-dv-title {
  font-size: 0.72rem;
  color: var(--text-2);
}
/* 归属标注：父不在当天时，子行必须能看出属于哪条主任务（角标 + 父标题，超长省略） */
.tv-dv-parent {
  flex-shrink: 0;
  display: inline-flex;
  align-items: center;
  gap: 2px;
  max-width: 40%;
  padding: 0 5px;
  font-size: 0.62rem;
  line-height: 15px;
  color: var(--text-4);
  background: var(--bg-card-soft);
  border-radius: var(--radius-pill);
  overflow: hidden;
  white-space: nowrap;
}
/* 父标题超长时省略：药丸自身保持定宽上限，不让长标题把时间列挤没 */
.tv-dv-parent-name {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
/* 前方圆点 = 完成开关：尺寸与列表行的 .todo-check 取齐（18px，可点面积不打折），
   视觉仍是原来的细描边圆点 */
.tv-dv-check {
  flex-shrink: 0;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 18px;
  height: 18px;
  padding: 0;
  border: 1.5px solid var(--border-strong);
  border-radius: 50%;
  background: transparent;
  color: var(--text-on-accent);
  cursor: pointer;
  transition: background 0.18s, border-color 0.18s, transform 0.18s;
}
.tv-dv-check:hover:not(:disabled) {
  border-color: var(--brand-500);
  background: var(--brand-50);
}
.tv-dv-check:active:not(:disabled) {
  transform: scale(0.9);
}
.tv-dv-check.on {
  background: var(--brand-500);
  border-color: var(--brand-500);
}
.tv-dv-check:disabled {
  opacity: 0.6;
  cursor: default;
}
/* 标题/时间区：点它打开编辑弹窗（铺满圆点右侧，空白处也落在它身上） */
.tv-dv-open {
  flex: 1;
  min-width: 0;
  display: flex;
  align-items: center;
  gap: 7px;
  padding: 0;
  border: 0;
  background: transparent;
  font: inherit;
  color: inherit;
  text-align: left;
  cursor: pointer;
}
.tv-dv-title {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.tv-dayview-row.done .tv-dv-title {
  color: var(--text-4);
  text-decoration: line-through;
}
.tv-dv-time {
  flex-shrink: 0;
  font-size: 0.68rem;
  color: var(--text-4);
}
/* 悬浮删除钮（当天明细行）：绝对定位在行右缘的预留位里，hover/键盘聚焦时淡入。
   不再用 width 0→22 过渡——挤压式展宽会让右侧时间戳横向跳动；
   预留位由 .tv-dayview-row 的 padding-right 常驻让出。
   图标与 hover 红底语义跟左列表 .todo-del 同款 */
.tv-dv-del {
  position: absolute;
  right: 3px;
  top: 50%;
  transform: translateY(-50%);
  width: 22px;
  height: 22px;
  padding: 0;
  border: none;
  border-radius: var(--radius-sm);
  background: transparent;
  color: var(--text-3);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  opacity: 0;
  pointer-events: none;
  transition: opacity 0.15s ease, background 0.18s, color 0.18s;
}
.tv-dayview-row:hover .tv-dv-del,
.tv-dayview-row:focus-within .tv-dv-del {
  opacity: 1;
  pointer-events: auto;
}
.tv-dv-del:hover {
  background: var(--c-red-soft);
  color: var(--c-red-ink);
}
/* 当天明细的分段标题：未完成 / 已完成各占一段，完成时间不与截止时间混排 */
.tv-dv-sub {
  display: flex;
  align-items: center;
  gap: 5px;
  margin: 5px 0 1px;
  padding: 0 6px;
  font-size: 0.62rem;
  font-weight: 700;
  color: var(--text-4);
}
.tv-dv-sub:first-child {
  margin-top: 0;
}
.tv-dv-sub .cnt {
  padding: 0 5px;
  font-weight: 600;
  line-height: 14px;
  color: var(--text-4);
  background: var(--bg-card-soft);
  border-radius: var(--radius-pill);
}
.tv-chip .time {
  flex-shrink: 0;
  margin-left: 4px;
  font-style: normal;
  color: var(--text-4);
}
.tv-week {
  display: grid;
  grid-template-columns: repeat(7, minmax(0, 1fr));
  gap: 5px;
}
.tv-weekcol {
  min-height: 180px;
  padding: 5px;
  border: 1px solid var(--border-soft);
  border-radius: var(--radius-sm);
  background: var(--bg-card-solid);
  /* 容器：同 .tv-cell，供周列头农历的 @container 缩号阶梯用 */
  container-type: inline-size;
}
.tv-weekcol.today {
  border-color: var(--brand-500);
}
.tv-weekhead {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 4px;
  font-size: 0.64rem;
  font-weight: 700;
  color: var(--text-3);
  margin-bottom: 4px;
}

/* ---- 四象限（左槽紧凑矩阵，Q7-E 定案）：格=软面版，行=紧凑复刻，拖拽高亮格 ----
   宽窗双栏主轴是横向 → 固定 40% 槽位；窄窗单栏主轴是纵向 → 占满剩余高度 */
.tv-quad {
  flex: 1;
  min-height: 0;
  min-width: 0;
  padding: 10px;
  display: flex;
  flex-direction: column;
  gap: 8px;
  overflow: hidden;
}
.tq-grid {
  flex: 1;
  min-height: 0;
  display: grid;
  grid-template-columns: 1fr 1fr;
  grid-template-rows: 1fr 1fr;
  gap: 10px;
}
.tq-cell {
  min-height: 0;
  display: flex;
  flex-direction: column;
  background: var(--bg-card-soft);
  border: 1px solid var(--border-soft);
  border-radius: 10px;
  padding: 4px 6px;
  overflow: hidden;
  position: relative;
}
.tq-cell.drag-over {
  border-color: color-mix(in srgb, var(--brand-500) 55%, transparent);
  box-shadow: var(--shadow-focus);
}
.tq-h {
  display: flex;
  align-items: center;
  gap: 5px;
  padding: 3px 2px 5px;
  flex-shrink: 0;
}
.tq-dot {
  width: 10px;
  height: 10px;
  border-radius: 50%;
  flex-shrink: 0;
  box-shadow: inset 0 0 0 1px rgb(0 0 0 / 12%);
}
.tq-name {
  font-size: 12px;
  font-weight: 650;
  color: var(--text-1);
  white-space: nowrap;
}
.tq-cnt {
  padding: 0 6px;
  border-radius: var(--radius-pill);
  background: var(--bg-card-solid);
  font-size: 10px;
  font-weight: 600;
  color: var(--text-3);
  line-height: 15px;
}
.tq-line {
  flex: 1;
  height: 1px;
  background: var(--border-strong);
  opacity: 0.35;
}
.tq-rows {
  flex: 1;
  min-height: 0;
  overflow: auto;
  display: flex;
  flex-direction: column;
}
.tq-row {
  display: flex;
  align-items: flex-start;
  gap: 5px;
  padding: 4px 2px;
  border-radius: var(--radius-sm);
  flex-wrap: wrap;
  cursor: default;
  user-select: none;
}
.tq-row:hover {
  background: var(--bg-card-soft);
}
.tq-row.dragging {
  opacity: 0.35;
}
.tq-row.done .tq-check {
  background: var(--brand-500);
  border-color: var(--brand-500);
  color: #fff;
}
.tq-row.done .tq-label {
  text-decoration: line-through;
  opacity: 0.55;
  color: var(--text-3);
}
.tq-check {
  flex-shrink: 0;
  width: 15px;
  height: 15px;
  margin-top: 1px;
  border: 1.2px solid var(--border-strong);
  border-radius: var(--radius-pill);
  background: transparent;
  display: flex;
  align-items: center;
  justify-content: center;
  color: transparent;
  padding: 0;
  cursor: pointer;
  transition: background 0.18s, border-color 0.18s;
}
.tq-check:hover {
  border-color: var(--brand-500);
  background: var(--brand-50);
}
.tq-check.sub {
  width: 13px;
  height: 13px;
}
.tq-pri {
  flex-shrink: 0;
  width: 9px;
  height: 9px;
  margin-top: 4px;
  border: none;
  border-radius: 50%;
  padding: 0;
  cursor: pointer;
  transition: transform 0.18s;
  /* 细暗环：vivid 色在亮玻璃/壁纸上仍收住边缘 */
  box-shadow: inset 0 0 0 1px rgb(0 0 0 / 12%);
}
.tq-pri:hover {
  transform: scale(1.35);
}
/* 紧凑行标题单行省略（2026-11-29 反馈「文本太长整段换行」）：截断即信号，
   全文看 tooltip（悬停）/ 双击进编辑弹层，不在矩阵里撑多行 */
.tq-label {
  flex: 1 1 0;
  min-width: 0;
  font-size: 12px;
  line-height: 1.4;
  color: var(--text-1);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
  cursor: text;
}
.tq-row.sub {
  padding-left: 0;
  margin-left: 20px;
}
.tq-row.sub .tq-label {
  font-size: 11px;
  color: var(--text-2);
}
.tq-row.sub.done .tq-label {
  text-decoration: line-through;
  opacity: 0.55;
  color: var(--text-3);
}
.tq-badge {
  flex-shrink: 0;
  align-self: center;
  display: inline-flex;
  align-items: center;
  border-radius: var(--radius-pill);
  padding: 0 7px;
  font-size: 9.5px;
  font-weight: 600;
  line-height: 14px;
}
.tq-badge.over {
  background: var(--c-red-soft);
  color: var(--c-red-ink);
}
.tq-badge.today {
  background: var(--c-orange-soft);
  color: var(--c-orange-ink);
}
.tq-badge.tmr {
  background: var(--brand-50);
  color: var(--brand-500);
}
.tq-badge.date {
  background: var(--bg-card-soft);
  color: var(--text-3);
}
.tq-subcnt {
  flex-shrink: 0;
  align-self: center;
  font-size: 9.5px;
  font-weight: 600;
  color: var(--text-3);
}
.tq-subs {
  flex-basis: 100%;
  display: flex;
  flex-direction: column;
  gap: 1px;
  margin-top: 1px;
}
.tq-empty {
  padding: 8px 4px;
  font-size: 11px;
  color: var(--text-3);
  text-align: center;
}
.tq-drop-hint {
  position: absolute;
  inset: auto 6px 6px;
  border: 1.5px dashed color-mix(in srgb, var(--brand-500) 50%, transparent);
  border-radius: 8px;
  background: var(--brand-50);
  padding: 5px;
  text-align: center;
  font-size: 10.5px;
  color: var(--text-3);
  pointer-events: none;
}
.tq-legend {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-wrap: wrap;
  padding: 2px 2px 0;
  font-size: 10.5px;
  color: var(--text-3);
  flex-shrink: 0;
}
.tq-lg {
  display: inline-flex;
  align-items: center;
  gap: 4px;
}
.tq-lg i {
  width: 9px;
  height: 9px;
  border-radius: 50%;
  box-shadow: inset 0 0 0 1px rgb(0 0 0 / 12%);
}
.tq-tip {
  margin-left: auto;
}

</style>
