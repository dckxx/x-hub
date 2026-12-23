<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref } from 'vue'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { convertFileSrc } from '@tauri-apps/api/core'
import { save } from '@tauri-apps/plugin-dialog'
import { emit, listen } from '@tauri-apps/api/event'
import { Boxes, Copy, Download, FileText, Pin, PinOff, Search, Trash2, X, ZoomIn } from '@lucide/vue'
import { isTauri, tauriApi, type ClipboardInfo, type ClipboardListKind, type ClipboardListItem, type ClipboardListPage } from '../api/tauri'
import { useShellThemeConfig } from '../composables/useShellThemeConfig'
import { useScrollbarHover } from '../composables/useScrollbarHover'
import { parseTimestamp } from '../utils/time'
import { formatShortcutForDisplay, IS_MAC, MOD_LABEL } from '../utils/platform'

// 轻量壳窗口（clipboard.html）：不加载全量 store。
// 主题自举：原 useTheme 对本窗口真正起作用的只有 config 的主题三轴/玻璃/沉浸/字号，
// 见 useShellThemeConfig（口径与 useTheme 逐条对齐）。
// 「存为速记 / 加入提示词」原先经 store.addNote/saveNote/addSnippet——那三个方法
// 除了调后端命令就只往 store.state 数组里 push，而本窗口从不读那些数组，故直接调
// 命令；跨窗口刷新照旧靠既有的 notes-changed / snippets-changed 广播（消费方在主窗）。
useShellThemeConfig()
useScrollbarHover()

const appWindow = isTauri() ? getCurrentWindow() : null
const keyword = ref('')
type KindFilter = 'all' | ClipboardListKind
const KIND_FILTERS: { value: KindFilter; label: string }[] = [
  { value: 'all', label: '全部' },
  { value: 'text', label: '文本' },
  { value: 'image', label: '图片' },
  { value: 'file', label: '文件' },
]
const kindFilter = ref<KindFilter>('all')
/** 当前搜索词 + 类型条件命中的总条数（后端同口径 count，分页判据与徽标都用它） */
const listTotal = ref(0)
const items = ref<ClipboardListItem[]>([])
const selected = ref(0)
const loading = ref(false)
const info = ref<ClipboardInfo>({ paused: false, max_items: 500, ttl_days: 7, total: 0, shortcut: IS_MAC ? 'Cmd+Option+V' : 'Ctrl+`' })
const listRef = ref<HTMLElement | null>(null)
const toasts = ref<{ id: number; text: string }[]>([])

// 滚动分页：徽标显示「关键词 + 类型筛选」后的命中总数（listTotal），列表按页续拉
const PAGE_SIZE = 50
const loadingMore = ref(false)
const pageFull = ref(true) // 上一页是否拉满；结合 listTotal 判断还有没有下一页

// 右键菜单状态
const ctx = ref<{ x: number; y: number; item: ClipboardListItem } | null>(null)

// 图片预览状态
const preview = ref<ClipboardListItem | null>(null)

let searchTimer: ReturnType<typeof setTimeout> | null = null
let toastId = 0

// 浮层根标记：透明窗口只渲染卡片本体
document.documentElement.dataset.clipboardWindow = ''

/**
 * 呼出本浮层的快捷键提示：走后端下发的配置（info.shortcut）并按平台格式化——
 * mac 上是 `⌥⌘V` 这类系统写法，Windows 上是 `Ctrl+\``。
 */
const shortcutLabel = computed(() => formatShortcutForDisplay(info.value.shortcut || 'Ctrl+`'))

const countText = computed(() => `${listTotal.value} 条`)

const hasMore = computed(() => pageFull.value && items.value.length < listTotal.value)

const emptyText = computed(() => {
  if (keyword.value.trim()) return '没有匹配的记录'
  if (kindFilter.value === 'all') return '暂无剪贴板记录'
  return `暂无${KIND_FILTERS.find((f) => f.value === kindFilter.value)?.label ?? ''}记录`
})

const hasPinned = computed(() => items.value.some((i) => i.is_pinned))

function toast(text: string) {
  const id = ++toastId
  toasts.value.push({ id, text })
  setTimeout(() => {
    toasts.value = toasts.value.filter((t) => t.id !== id)
  }, 1600)
}

function firstLine(text: string): string {
  const line = text.split('\n')[0]?.trim() ?? ''
  return line.length > 40 ? line.slice(0, 40) + '…' : line
}

// 请求序号：loadList 递增使所有在途请求（含旧 loadMore）作废——浮层隐藏再唤起 /
// 搜索词变化时，旧 invoke 若在重拉之后才返回，其整页数据会 append 进新列表
// （按 id 去重拦不住：新列表 id 集合不含旧页 id），列表混入不匹配/重复条目
let requestEpoch = 0

/** 后端 `clipboard_list` 的返回归一化：新接口是 `{items,total}`；开发态前端热更新时
 *  Rust 进程可能还是旧版（返回裸数组）。此时退回「items=数组、total=本页条数」，
 *  至少不把 items 写成 undefined 导致模板永久停在「加载中…」——重启应用后类型筛选恢复 */
function normalizeClipboardPage(raw: unknown): ClipboardListPage {
  if (Array.isArray(raw)) return { items: raw as ClipboardListItem[], total: raw.length }
  const page = raw as Partial<ClipboardListPage> | null | undefined
  if (page && Array.isArray(page.items)) {
    return { items: page.items, total: typeof page.total === 'number' ? page.total : page.items.length }
  }
  return { items: [], total: 0 }
}

async function loadList() {
  if (!isTauri()) return
  const ep = ++requestEpoch
  loading.value = true
  try {
    const kw = keyword.value.trim()
    const kind = kindFilter.value === 'all' ? undefined : kindFilter.value
    const raw = await tauriApi.clipboardList(kw || undefined, PAGE_SIZE, 0, kind)
    const page = normalizeClipboardPage(raw)
    if (ep !== requestEpoch) return // 已被更新的请求作废
    items.value = page.items
    listTotal.value = page.total
    pageFull.value = items.value.length >= PAGE_SIZE
    selected.value = 0
    requestThumbs()
    await nextTick()
    if (listRef.value) listRef.value.scrollTop = 0
  } catch {
    // 拉取失败：清掉拉满标记，避免按旧总数继续无休止翻页
    pageFull.value = false
  } finally {
    loading.value = false
  }
}

// 滚动到底拉下一页；offset=已加载条数（后端 LIMIT/OFFSET）
async function loadMore() {
  if (!isTauri() || loading.value || loadingMore.value || !hasMore.value) return
  const ep = requestEpoch
  loadingMore.value = true
  try {
    const kw = keyword.value.trim()
    const kind = kindFilter.value === 'all' ? undefined : kindFilter.value
    const raw = await tauriApi.clipboardList(kw || undefined, PAGE_SIZE, items.value.length, kind)
    const page = normalizeClipboardPage(raw)
    if (ep !== requestEpoch || kw !== keyword.value.trim()) return // 请求已被作废
    pageFull.value = page.items.length >= PAGE_SIZE
    listTotal.value = page.total
    if (page.items.length > 0) {
      // 分页期间若来了新复制记录，offset 窗口会整体平移导致跨页重复，按 id 去重
      const seen = new Set(items.value.map((i) => i.id))
      items.value = [...items.value, ...page.items.filter((p) => !seen.has(p.id))]
      requestThumbs()
    }
  } catch {
    pageFull.value = false // 拉取失败即止损，避免滚动事件反复重试打后端
  } finally {
    loadingMore.value = false
  }
}

function onListScroll() {
  const el = listRef.value
  if (!el) return
  if (el.scrollTop + el.clientHeight >= el.scrollHeight - 140) void loadMore()
}

async function loadInfo() {
  if (!isTauri()) return
  try {
    info.value = await tauriApi.clipboardGetInfo()
  } catch {
    // 命令未就绪时使用默认值
  }
}

function reset() {
  keyword.value = ''
  ctx.value = null
  void loadList()
  void loadInfo()
}

// 浮层以「无激活」方式显示（不抢前台焦点，原输入框保持焦点可直接粘贴）。
// Rust 侧显示后派发 clipboard-shown 通知刷新列表；聚焦搜索框触发激活后
// 焦点事件同样会走到这里刷新。
function onShown() {
  reset()
}

// 窗口获得焦点 = 已激活（用户点击过搜索框），重置列表。
// 失焦关闭由 Rust 侧 dismiss 监视（前台切到其他窗口）与 Esc 全局热键负责，
// 不再在这里直接 hide——直接隐藏不会注销 Esc 热键，还会跳过焦点归还。
function onFocusChanged({ payload }: { payload: boolean }) {
  if (payload) {
    reset()
  }
}

// 点击搜索框开始键盘操作时激活浮层（清除 WS_EX_NOACTIVATE 并拿到前台焦点），
// 之后 ↑↓/Enter/Esc 与输入才能落到本窗口；纯鼠标点条目粘贴无需激活。
function onSearchFocus() {
  if (isTauri()) void tauriApi.clipboardActivate()
}

onMounted(async () => {
  // 不再 loadInitialData()：这里原先只是为了让 store 有数据可供 addNote/saveNote
  // 之类的方法内部使用，而本窗口只读剪贴板自身数据（loadList/loadInfo 各自拉）。
  // 那份全量数据（资源/笔记/待办/便签/提示词…）是浮层 renderer 活堆的大头。
  //
  // 隐藏预创建时不预拉列表：50 条剪贴板条目里的图片缩略图会常驻 renderer 堆
  // （解码位图低内存档吐不掉）。首次唤起由 clipboard-shown → onShown 拉取；
  // 若可见性判断拿不到（旧运行时/非 Tauri），按原行为先拉一次，避免空面板。
  let visible = false
  try {
    visible = (await appWindow?.isVisible()) ?? false
  } catch {
    visible = false
  }
  if (visible) reset()
  appWindow?.onFocusChanged(onFocusChanged)
  if (isTauri()) {
    await listen('clipboard-shown', onShown)
    // 收起时清空列表/图片预览，释放缩略图解码位图（Rust hide_overlay_window 派发）
    await listen('clipboard-hidden', () => {
      items.value = []
      preview.value = null
      ctx.value = null
      keyword.value = ''
      kindFilter.value = 'all'
      listTotal.value = 0
      selected.value = 0
      // 停掉缩略图队列：隐藏后还在飞的任务完成后不再写回、不再启动队列下一项；
      // 已排队的整页任务直接丢弃（否则收起浮层后仍在后台连续解码几十张 4K 截图）
      thumbEpoch++
      thumbQueue.length = 0
      thumbUrls.value = {}
      thumbPending.clear()
      thumbObserver?.disconnect()
    })
  }
  document.addEventListener('keydown', onKeydown)
})

onBeforeUnmount(() => {
  document.removeEventListener('keydown', onKeydown)
  if (searchTimer) clearTimeout(searchTimer)
  thumbObserver?.disconnect()
})

// ---- 交互 ----

async function pasteItem(item: ClipboardListItem) {
  if (!isTauri()) return
  try {
    // Rust 侧：写入剪贴板 → 条目挪到最前；若唤起前是本应用主窗口，
    // 由主窗口 JS 直接插回原输入框（不依赖焦点时序的 Ctrl+V 注入）
    await tauriApi.clipboardPaste(item.id)
  } catch (e) {
    toast(`粘贴失败：${String(e)}`)
  }
}

// 浮层以无激活方式显示时 WebView 不持有焦点，click（mouseup 合成）在部分场景不可靠；
// 改在 mousedown 即触发粘贴，并 preventDefault 阻止 WebView 抢走输入焦点
// （否则源应用的输入框会失焦，注入的粘贴键找不到目标）。按钮等控件走 @click.stop 不受影响。
function onItemMouseDown(e: MouseEvent, item: ClipboardListItem) {
  if (e.button !== 0) return
  const t = e.target as HTMLElement
  if (t.closest('button')) return
  e.preventDefault()
  void pasteItem(item)
}

async function onCopy(item: ClipboardListItem) {
  if (!isTauri()) return
  try {
    await tauriApi.clipboardCopy(item.id)
    // mac 上复制后要靠用户自己按 ⌘V 粘回目标应用（不注入按键），提示里把下一步说清
    toast(IS_MAC ? `已复制，按 ${MOD_LABEL}V 粘贴` : '已复制')
  } catch (e) {
    toast(`复制失败：${String(e)}`)
  }
}

// 列表项的 content 只是前 200 字符的预览（2026-12-15 列表瘦身），这两个动作需要全文：
// 先按 id 取整条，再落库。直接用 item.content 会把正文截掉——这是瘦身最容易踩的回归
async function onSaveNote(item: ClipboardListItem) {
  if (!isTauri()) return
  try {
    const full = await tauriApi.clipboardGet(item.id)
    const title = firstLine(full.content) || '无标题速记'
    // 直接调命令（原 store.addNote + saveNote 两个包装）：createNoteIn 的 content 参数
    // 已是完整正文，无需再 updateNote 补一次；folderId=null 落树根，与 addNote 默认一致
    await tauriApi.createNoteIn(title, full.content, null, '')
    await emit('notes-changed')
    toast('已存为速记')
  } catch (e) {
    toast(`保存失败：${String(e)}`)
  }
}

async function onSavePrompt(item: ClipboardListItem) {
  if (!isTauri()) return
  try {
    const full = await tauriApi.clipboardGet(item.id)
    const title = firstLine(full.content) || '未命名提示词'
    await tauriApi.createSnippet(title, full.content)
    await emit('snippets-changed')
    toast('已加入提示词库')
  } catch (e) {
    toast(`保存失败：${String(e)}`)
  }
}

async function onTogglePin(item: ClipboardListItem) {
  if (!isTauri()) return
  try {
    const updated = await tauriApi.clipboardTogglePin(item.id)
    const idx = items.value.findIndex((i) => i.id === item.id)
    if (idx >= 0) items.value[idx] = updated
    items.value = [...items.value].sort((a, b) => {
      if (a.is_pinned !== b.is_pinned) return a.is_pinned ? -1 : 1
      return b.updated_at.localeCompare(a.updated_at)
    })
    toast(updated.is_pinned ? '已置顶（豁免自动清理）' : '已取消置顶')
  } catch (e) {
    toast(`操作失败：${String(e)}`)
  }
}

async function onDelete(item: ClipboardListItem) {
  if (!isTauri()) return
  try {
    await tauriApi.clipboardDelete(item.id)
    items.value = items.value.filter((i) => i.id !== item.id)
    delete thumbUrls.value[item.id]
    info.value.total = Math.max(0, info.value.total - 1)
    listTotal.value = Math.max(0, listTotal.value - 1)
    ctx.value = null
    toast('已删除')
  } catch (e) {
    toast(`删除失败：${String(e)}`)
  }
}

function previewImage(item: ClipboardListItem) {
  if (!item.image_path) return
  ctx.value = null
  preview.value = item
}

function closePreview() {
  preview.value = null
}

async function onSaveImage(item: ClipboardListItem) {
  if (!isTauri()) return
  const src = item.image_path
  if (!src) return
  // 快照可能是 .bmp（截图类应用只往剪贴板写 DIB 位图），默认名统一给 .png，由后端按扩展名转码
  const name = (src.split(/[\\/]/).pop() ?? 'image.png').replace(/\.bmp$/i, '.png')
  try {
    const dest = await save({
      defaultPath: name,
      filters: [{ name: '图片', extensions: ['png', 'bmp'] }],
    })
    if (!dest) return
    await tauriApi.clipboardExportImage(item.id, dest)
    toast('图片已保存')
  } catch (e) {
    toast(`保存失败：${String(e)}`)
  }
}

async function onClear() {
  if (!isTauri()) return
  try {
    await tauriApi.clipboardClear()
    items.value = []
    thumbUrls.value = {}
    thumbQueue.length = 0
    pageFull.value = false
    info.value.total = 0
    listTotal.value = 0
    toast('历史已清空')
  } catch (e) {
    toast(`清空失败：${String(e)}`)
  }
}

async function onTogglePause() {
  if (!isTauri()) return
  const next = !info.value.paused
  try {
    await tauriApi.clipboardSetPaused(next)
    info.value.paused = next
    toast(next ? '已暂停记录' : '已恢复记录')
  } catch (e) {
    toast(`操作失败：${String(e)}`)
  }
}

function onSearchInput() {
  if (searchTimer) clearTimeout(searchTimer)
  searchTimer = setTimeout(() => void loadList(), 300)
}

/** 顶部类型分区：切换后重置游标并从第一页按「关键词 + 类型」重拉 */
function setKindFilter(value: KindFilter) {
  if (kindFilter.value === value) return
  kindFilter.value = value
  ctx.value = null
  selected.value = 0
  void loadList()
}

// 窗口拖动：整个顶部搜索栏（含输入框空白处，仍避开按钮）按下后指针发生实际位移才启动拖动，
// 避免单纯点击误触发（点击输入框打字不受影响）。
// Windows 模态拖动循环中鼠标松开事件会被 WebView 吞掉，参考 DetachedStickyWindow 实现。
const DRAG_THRESHOLD = 4
let dragPending: { x: number; y: number } | null = null

function onHeaderMouseDown(e: MouseEvent) {
  if (!appWindow || e.button !== 0) return
  const target = e.target as HTMLElement
  if (target.closest('button')) return
  dragPending = { x: e.screenX, y: e.screenY }
}

function onHeaderMouseMove(e: MouseEvent) {
  if (!dragPending || !appWindow) return
  const dx = e.screenX - dragPending.x
  const dy = e.screenY - dragPending.y
  if (dx * dx + dy * dy >= DRAG_THRESHOLD * DRAG_THRESHOLD) {
    dragPending = null
    void appWindow.startDragging()
  }
}

function onHeaderMouseUp() {
  dragPending = null
}

function scrollSelectedIntoView() {
  listRef.value
    ?.querySelector(`[data-cb-idx="${selected.value}"]`)
    ?.scrollIntoView({ block: 'nearest' })
}

function onKeydown(e: KeyboardEvent) {
  if (e.key === 'Escape') {
    e.preventDefault()
    // 图片预览打开时先关预览，否则收起浮层
    if (preview.value) {
      preview.value = null
      return
    }
    // 收起并恢复唤起前窗口焦点（Esc 时前台仍是浮层，需主动归还焦点）
    if (isTauri()) void tauriApi.clipboardHide()
    else void appWindow?.hide()
    return
  }
  if (e.key === 'ArrowDown') {
    e.preventDefault()
    if (items.value.length === 0) return
    if (selected.value === items.value.length - 1) void loadMore()
    selected.value = (selected.value + 1) % items.value.length
    scrollSelectedIntoView()
  } else if (e.key === 'ArrowUp') {
    e.preventDefault()
    if (items.value.length === 0) return
    selected.value = (selected.value - 1 + items.value.length) % items.value.length
    scrollSelectedIntoView()
  } else if (e.key === 'Enter') {
    e.preventDefault()
    const item = items.value[selected.value]
    if (item) void pasteItem(item)
  }
}

function onContextMenu(e: MouseEvent, item: ClipboardListItem) {
  e.preventDefault()
  const x = Math.min(e.clientX, window.innerWidth - 168)
  const y = Math.min(e.clientY, window.innerHeight - 210)
  ctx.value = { x, y, item }
}

function onCtxAction(fn: () => Promise<void>) {
  void fn().finally(() => {
    ctx.value = null
  })
}

function relTime(ts: string): string {
  const diff = Date.now() - parseTimestamp(ts)
  if (diff < 60_000) return '刚刚'
  if (diff < 3_600_000) return `${Math.floor(diff / 60_000)} 分钟前`
  if (diff < 86_400_000) return `${Math.floor(diff / 3_600_000)} 小时前`
  return `${Math.floor(diff / 86_400_000)} 天前`
}

function typeLabel(item: ClipboardListItem): string {
  if (item.kind === 'image') return '图片'
  if (item.kind === 'file') return '文件'
  if (/^https?:\/\//.test(item.content.trim())) return '链接'
  if (/[{}[\]]|=>|fn\s*\(|function|class\s+\w/.test(item.content)) return '代码'
  return '文本'
}

// ---- 列表缩略图（2026-12-15）----
// 列表 `<img>` 原先经 asset 协议直读原图：截图类应用写入的 CF_DIB 落盘为未压缩 .bmp，
// 一张 1080p 截图约 6 MB、4K 约 25 MB，首屏十几张就是上百 MB IO。改为向后端要缩略图
//（最长边 128px 的 PNG，几 KB～几十 KB；无缓存时后端现生成并落盘，之后命中）。
// 只影响列表展示：放大预览（imageSrc）、复制 / 粘贴 / 导出一律仍走原图 image_path。
const thumbUrls = ref<Record<number, string>>({})
const thumbPending = new Set<number>()
/**
 * 请求走「队列 + 并发窗口」（2026-12-17 修）：后端每张未缓存的图解码是百毫秒级、且在进程级
 * THUMB_LOCK 上串行，首开一页几十张同时 invoke 只是把排队搬到后端——切搜索后新列表的请求要排在
 * 几十个旧请求后面。这里最多 THUMB_CONCURRENCY 个在飞、其余按列表顺序排队；列表更新时清掉尚未
 * 开始的旧任务（在飞的最多 N 个，完成后只写缓存、无害）
 */
const THUMB_CONCURRENCY = 3
const thumbQueue: ClipboardListItem[] = []
let thumbInFlight = 0
/** 缩略图轮次：隐藏浮层时递增，使在飞请求的结果作废、不再重启队列 */
let thumbEpoch = 0

function thumbSrc(item: ClipboardListItem): string {
  return thumbUrls.value[item.id] ?? ''
}

async function loadThumb(item: ClipboardListItem) {
  if (!isTauri() || !item.image_path) return
  const epoch = thumbEpoch
  thumbPending.add(item.id)
  thumbInFlight++
  try {
    const path = await tauriApi.clipboardThumb(item.id)
    if (epoch === thumbEpoch) thumbUrls.value[item.id] = convertFileSrc(path)
  } catch {
    // 生成失败（快照损坏 / 被手动删掉）：回退原图，至少还能显示；原图也没了就是破图，与原行为一致
    if (epoch === thumbEpoch) thumbUrls.value[item.id] = convertFileSrc(item.image_path)
  } finally {
    thumbPending.delete(item.id)
    thumbInFlight--
    if (epoch === thumbEpoch) pumpThumbs()
  }
}

/** 从队头补满并发窗口（每个请求完成后再调，滚动续拉后的新条目自然接在后面） */
function pumpThumbs() {
  while (thumbInFlight < THUMB_CONCURRENCY && thumbQueue.length) {
    const next = thumbQueue.shift()
    if (!next) break
    if (!thumbUrls.value[next.id] && !thumbPending.has(next.id)) void loadThumb(next)
  }
}

/** 视口内才请求缩略图（IntersectionObserver）：首屏一页 50 条图片只在滚到时才向后端解码 */
let thumbObserver: IntersectionObserver | null = null

function ensureThumbObserver(): IntersectionObserver | null {
  if (typeof IntersectionObserver === 'undefined') return null
  if (!thumbObserver) {
    thumbObserver = new IntersectionObserver(
      (entries) => {
        let changed = false
        for (const en of entries) {
          if (!en.isIntersecting) continue
          const el = en.target as HTMLElement
          const id = Number(el.dataset.thumbId)
          if (!id) continue
          const it = items.value.find((x) => x.id === id)
          if (
            it &&
            it.kind === 'image' &&
            it.image_path &&
            !thumbUrls.value[id] &&
            !thumbPending.has(id) &&
            !thumbQueue.some((q) => q.id === id)
          ) {
            thumbQueue.push(it)
            changed = true
          }
          thumbObserver?.unobserve(el)
        }
        if (changed) pumpThumbs()
      },
      { root: listRef.value ?? null, rootMargin: '200px 0px' },
    )
  }
  return thumbObserver
}

/** 列表更新后对「出现在视口里」的图片条目排队请求（有缓存的后端秒回；浏览器不支持时回退全量） */
function requestThumbs() {
  if (!isTauri()) return
  thumbQueue.length = 0
  const io = ensureThumbObserver()
  if (!io) {
    for (const it of items.value) {
      if (it.kind === 'image' && it.image_path && !thumbUrls.value[it.id] && !thumbPending.has(it.id)) {
        thumbQueue.push(it)
      }
    }
    pumpThumbs()
    return
  }
  io.disconnect()
  nextTick(() => {
    for (const el of document.querySelectorAll<HTMLElement>('[data-thumb-id]')) {
      const id = Number(el.dataset.thumbId)
      const it = items.value.find((x) => x.id === id)
      if (it && it.kind === 'image' && it.image_path && !thumbUrls.value[id] && !thumbPending.has(id)) {
        io.observe(el)
      }
    }
  })
}

function imageSrc(item: ClipboardListItem | null): string {
  if (!item?.image_path) return ''
  return isTauri() ? convertFileSrc(item.image_path) : ''
}

function fileName(item: ClipboardListItem): string {
  const first = item.file_paths[0] ?? ''
  const name = first.split(/[\\/]/).pop() ?? ''
  return name || first
}
</script>

<template>
  <div class="clipboard-overlay">
    <div class="cb-panel">
      <!-- 搜索框（顶部：按住可拖动窗口） -->
      <div
        class="cb-search"
        @mousedown="onHeaderMouseDown"
        @mousemove="onHeaderMouseMove"
        @mouseup="onHeaderMouseUp"
        @mouseleave="onHeaderMouseUp"
      >
        <Search :size="15" :stroke-width="2.2" class="cb-search-icon" />
        <input
          v-model="keyword"
          class="cb-input"
          type="text"
          placeholder="搜索剪贴板历史…"
          autocomplete="off"
          spellcheck="false"
          @focus="onSearchFocus"
          @input="onSearchInput"
        />
        <span class="cb-count">{{ countText }}</span>
      </div>

      <!-- 类型分区：全部 / 文本 / 图片 / 文件（与搜索词按 AND 组合） -->
      <div class="cb-kinds" role="tablist" aria-label="按类型筛选剪贴板">
        <button
          v-for="t in KIND_FILTERS"
          :key="t.value"
          class="cb-kind-tab"
          :class="{ active: kindFilter === t.value }"
          type="button"
          role="tab"
          :aria-selected="kindFilter === t.value"
          @click="setKindFilter(t.value)"
        >
          {{ t.label }}
        </button>
      </div>

      <!-- 列表 -->
      <div ref="listRef" class="cb-list" @scroll="onListScroll">
        <template v-if="items.length">
          <div v-if="hasPinned" class="cb-section">置顶</div>
          <div
            v-for="(item, idx) in items"
            :key="item.id"
            :data-cb-idx="idx"
            :data-thumb-id="item.kind === 'image' && item.image_path ? item.id : undefined"
            class="cb-item"
            :class="{ selected: idx === selected }"
            @mousedown="onItemMouseDown($event, item)"
            @contextmenu="onContextMenu($event, item)"
          >
            <Pin v-if="item.is_pinned" :size="12" :stroke-width="2.2" class="cb-pin" />
            <!-- 缩略图就位前落到下方 cb-type 占位（显示「图片」），就位后自动切换；
                 放大预览 / 复制 / 导出仍走原图（imageSrc） -->
            <img
              v-else-if="item.kind === 'image' && thumbSrc(item)"
              :src="thumbSrc(item)"
              class="cb-thumb"
              loading="lazy"
              alt=""
              title="点击放大预览"
              @mousedown.stop="previewImage(item)"
            />
            <span v-else class="cb-type">{{ typeLabel(item) }}</span>
            <div class="cb-body">
              <template v-if="item.kind === 'image'">
                <div class="cb-content">图片</div>
              </template>
              <template v-else-if="item.kind === 'file'">
                <div class="cb-content" :title="item.file_paths.join('\n')">{{ fileName(item) }}</div>
                <div v-if="item.file_paths.length > 1" class="cb-file-count">
                  {{ item.file_paths.length }} 个文件
                </div>
              </template>
              <div v-else class="cb-content" :title="item.content">{{ item.content }}</div>
              <div class="cb-meta">
                <span v-if="item.source_app" class="cb-src">{{ item.source_app }}</span>
                <span v-if="item.source_app" class="cb-dot">·</span>
                <span>{{ relTime(item.updated_at) }}</span>
              </div>
            </div>
            <div class="cb-actions">
              <button class="cb-a" title="复制" @click.stop="onCopy(item)">
                <Copy :size="14" :stroke-width="2" />
              </button>
              <button v-if="item.kind === 'text'" class="cb-a" title="存为速记" @click.stop="onSaveNote(item)">
                <FileText :size="14" :stroke-width="2" />
              </button>
              <button v-if="item.kind === 'text'" class="cb-a" title="加入提示词库" @click.stop="onSavePrompt(item)">
                <Boxes :size="14" :stroke-width="2" />
              </button>
              <button class="cb-a danger" title="删除" @click.stop="onDelete(item)">
                <Trash2 :size="14" :stroke-width="2" />
              </button>
            </div>
          </div>
        </template>
        <div v-else-if="loading" class="cb-empty">加载中…</div>
        <div v-else class="cb-empty">{{ emptyText }}</div>
      </div>

      <!-- 底部栏 -->
      <div class="cb-footer">
        <div class="cb-hints">
          <span class="cb-kbd">单击 / Enter</span> 粘贴
          <span class="cb-kbd">↑↓</span> 选择
          <span class="cb-kbd">Esc</span> 关闭
          <!-- 呼出键与权限提示只在 mac 显示：Windows 浮层保持原样（不新增一行） -->
          <template v-if="IS_MAC">
            <span class="cb-kbd">{{ shortcutLabel }}</span> 唤起
            <!-- mac 没有 Windows 那种「无障碍注入」默认授权：合成 ⌘V 需要辅助功能权限，
                 首次使用静默失败过一次才知道要授权，这里给一行小字交代（不做弹窗） -->
            <span class="cb-perm">首次使用可能需要在系统设置中授予辅助功能权限</span>
          </template>
        </div>
        <div class="cb-tools">
          <button class="cb-toggle" :class="{ on: info.paused }" @click="onTogglePause">
            <span class="cb-switch"></span>
            {{ info.paused ? '已暂停' : '暂停记录' }}
          </button>
          <button class="cb-clear" title="清空历史" @click="onClear">
            <Trash2 :size="13" :stroke-width="2" />
          </button>
        </div>
      </div>
    </div>

    <!-- 右键菜单 -->
    <Teleport to="body">
      <Transition name="cb-fade">
        <div
          v-if="ctx"
          class="cb-ctx"
          :style="{ left: ctx.x + 'px', top: ctx.y + 'px' }"
          @click.stop
        >
          <div class="cb-ctx-item" @click="onCtxAction(() => onCopy(ctx!.item))">
            <Copy :size="13" :stroke-width="2" /> 复制
          </div>
          <div v-if="ctx.item.kind === 'image'" class="cb-ctx-item" @click="previewImage(ctx.item)">
            <ZoomIn :size="13" :stroke-width="2" /> 查看大图
          </div>
          <div v-if="ctx.item.kind === 'image'" class="cb-ctx-item" @click="onCtxAction(() => onSaveImage(ctx!.item))">
            <Download :size="13" :stroke-width="2" /> 保存图片
          </div>
          <div v-if="ctx.item.kind === 'text'" class="cb-ctx-item" @click="onCtxAction(() => onSaveNote(ctx!.item))">
            <FileText :size="13" :stroke-width="2" /> 存为速记
          </div>
          <div v-if="ctx.item.kind === 'text'" class="cb-ctx-item" @click="onCtxAction(() => onSavePrompt(ctx!.item))">
            <Boxes :size="13" :stroke-width="2" /> 加入提示词库
          </div>
          <div class="cb-ctx-sep"></div>
          <div class="cb-ctx-item" @click="onCtxAction(() => onTogglePin(ctx!.item))">
            <Pin v-if="ctx.item.is_pinned" :size="13" :stroke-width="2" />
            <PinOff v-else :size="13" :stroke-width="2" />
            <span>{{ ctx.item.is_pinned ? '取消置顶' : '置顶' }}</span>
          </div>
          <div class="cb-ctx-item danger" @click="onCtxAction(() => onDelete(ctx!.item))">
            <Trash2 :size="13" :stroke-width="2" /> 删除
          </div>
        </div>
      </Transition>
    </Teleport>

    <!-- 图片预览 -->
    <Teleport to="body">
      <Transition name="cb-fade">
        <div v-if="preview" class="cb-preview" @click="closePreview">
          <div class="cb-preview-card" @click.stop>
            <img :src="imageSrc(preview)" class="cb-preview-img" alt="" />
            <button class="cb-preview-close" title="关闭" @click="closePreview">
              <X :size="16" :stroke-width="2" />
            </button>
          </div>
        </div>
      </Transition>
    </Teleport>

    <!-- Toast -->
    <div class="cb-toasts">
      <TransitionGroup name="cb-toast">
        <div v-for="t in toasts" :key="t.id" class="cb-toast">{{ t.text }}</div>
      </TransitionGroup>
    </div>
  </div>
</template>

<style scoped>
.clipboard-overlay {
  position: relative;
  width: 100vw;
  height: 100vh;
  display: flex;
  padding: 0;
  box-sizing: border-box;
  -webkit-app-region: no-drag;
}

.cb-panel {
  display: flex;
  flex-direction: column;
  width: 100%;
  height: 100%;
  background: var(--bg-card-solid);
  border: 1px solid var(--border-soft);
  border-radius: 12px;
  box-shadow: var(--shadow-dock);
  backdrop-filter: blur(18px) saturate(140%);
  -webkit-backdrop-filter: blur(18px) saturate(140%);
  overflow: hidden;
  animation: cb-pop 0.16s ease-out;
}
/* 整条选择器包进一个 :global()：「:global(前缀) 后代」写法会被 lightningcss 管线丢弃 */
:global([data-theme="dark"] .cb-panel) {
  background: rgba(30, 31, 44, 0.92);
}
@keyframes cb-pop {
  from {
    opacity: 0;
    transform: scale(0.97) translateY(-4px);
  }
  to {
    opacity: 1;
    transform: none;
  }
}

/* 搜索框 */
.cb-search {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 12px 14px;
  border-bottom: 1px solid var(--border-soft);
  flex-shrink: 0;
  cursor: grab;
  user-select: none;
}
.cb-search-icon {
  color: var(--text-3);
  flex: none;
}
.cb-input {
  flex: 1;
  border: none;
  outline: none;
  background: transparent;
  font: inherit;
  font-size: 0.875rem;
  color: var(--text-1);
}
.cb-input::placeholder {
  color: var(--text-3);
}
.cb-count {
  font-size: 0.6875rem;
  color: var(--text-3);
  flex: none;
  font-variant-numeric: tabular-nums;
}

/* 类型分区 */
.cb-kinds {
  display: flex;
  align-items: center;
  gap: 2px;
  padding: 6px 10px;
  border-bottom: 1px solid var(--border-soft);
  flex-shrink: 0;
}
.cb-kind-tab {
  border: none;
  background: transparent;
  color: var(--text-3);
  font: inherit;
  font-size: 0.6875rem;
  line-height: 1.2;
  padding: 5px 10px;
  border-radius: 6px;
  cursor: pointer;
  transition: color 0.12s, background 0.12s;
}
.cb-kind-tab:hover {
  color: var(--text-1);
  background: var(--bg-card-soft);
}
.cb-kind-tab.active {
  color: var(--brand-500);
  background: var(--brand-50);
  font-weight: 600;
}

/* 列表 */
.cb-list {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  padding: 6px;
  scroll-behavior: smooth;
}
.cb-list::-webkit-scrollbar {
  width: 8px;
}
.cb-list::-webkit-scrollbar-thumb {
  background: var(--border-strong);
  border-radius: 4px;
  border: 2px solid transparent;
  background-clip: content-box;
}
.cb-section {
  font-size: 0.6875rem;
  font-weight: 600;
  color: var(--text-3);
  padding: 10px 12px 4px;
  letter-spacing: 0.04em;
}
.cb-item {
  display: flex;
  align-items: flex-start;
  gap: 10px;
  padding: 9px 10px;
  border-radius: 8px;
  cursor: default;
  transition: background 0.12s ease-out;
}
.cb-item:hover {
  background: var(--bg-card-soft);
}
.cb-item.selected {
  background: var(--brand-50);
  box-shadow: inset 0 0 0 1px color-mix(in srgb, var(--accent) 30%, transparent);
}
.cb-pin {
  flex: none;
  color: var(--c-yellow-ink);
  margin-top: 1px;
}
.cb-type {
  flex: none;
  font-size: 0.625rem;
  color: var(--text-3);
  background: var(--bg-card-soft);
  border-radius: 4px;
  padding: 1px 5px;
  margin-top: 1px;
  letter-spacing: 0.02em;
}
.cb-thumb {
  flex: none;
  width: 42px;
  height: 42px;
  border-radius: 6px;
  object-fit: cover;
  border: 1px solid var(--border-soft);
  background: var(--bg-card-soft);
  margin-top: 1px;
}
.cb-body {
  flex: 1;
  min-width: 0;
}
.cb-content {
  font-size: 0.8125rem;
  line-height: 1.5;
  color: var(--text-1);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.cb-file-count {
  margin-top: 3px;
  font-size: 0.6875rem;
  color: var(--text-3);
}
.cb-meta {
  display: flex;
  align-items: center;
  gap: 6px;
  margin-top: 3px;
  font-size: 0.6875rem;
  color: var(--text-3);
}
.cb-src {
  max-width: 140px;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.cb-dot {
  opacity: 0.5;
}
.cb-actions {
  display: flex;
  gap: 2px;
  flex: none;
  opacity: 0;
  transition: opacity 0.12s ease-out;
  align-items: center;
}
.cb-item:hover .cb-actions,
.cb-item.selected .cb-actions {
  opacity: 1;
}
.cb-a {
  width: 26px;
  height: 26px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  border: none;
  background: transparent;
  border-radius: 6px;
  color: var(--text-3);
  cursor: pointer;
  transition: all 0.12s;
}
.cb-a:hover {
  background: var(--bg-card-solid);
  color: var(--text-1);
  box-shadow: var(--shadow-card);
}
.cb-a.danger:hover {
  color: var(--c-red-ink);
  background: var(--c-red-soft);
}
.cb-empty {
  padding: 44px 0;
  text-align: center;
  color: var(--text-3);
  font-size: 0.75rem;
}

/* 底部 */
.cb-footer {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 8px 12px;
  border-top: 1px solid var(--border-soft);
  font-size: 0.6875rem;
  color: var(--text-3);
  flex-shrink: 0;
}
.cb-hints {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}
.cb-kbd {
  font-family: ui-monospace, SFMono-Regular, Consolas, monospace;
  font-size: 0.625rem;
  background: var(--bg-card-soft);
  border: 1px solid var(--border-soft);
  border-radius: 4px;
  padding: 1px 5px;
}
.cb-perm {
  font-size: 0.625rem;
  color: var(--text-4);
  line-height: 1.4;
}
.cb-tools {
  display: flex;
  align-items: center;
  gap: 8px;
}
.cb-toggle {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  border: none;
  background: none;
  color: var(--text-3);
  font: inherit;
  font-size: 0.6875rem;
  cursor: pointer;
  border-radius: 4px;
  padding: 2px 4px;
  transition: color 0.12s;
}
.cb-toggle:hover {
  color: var(--text-2);
}
.cb-toggle.on {
  color: var(--c-yellow-ink);
}
.cb-switch {
  width: 26px;
  height: 15px;
  border-radius: 999px;
  background: var(--border-strong);
  position: relative;
  transition: background 0.15s;
  flex: none;
}
.cb-switch::after {
  content: '';
  position: absolute;
  top: 2px;
  left: 2px;
  width: 11px;
  height: 11px;
  border-radius: 50%;
  background: #fff;
  transition: transform 0.15s ease-out;
  box-shadow: 0 1px 2px rgba(0, 0, 0, 0.2);
}
.cb-toggle.on .cb-switch {
  background: var(--c-yellow-ink);
}
.cb-toggle.on .cb-switch::after {
  transform: translateX(11px);
}
.cb-clear {
  width: 24px;
  height: 24px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  border: none;
  background: none;
  color: var(--text-3);
  border-radius: 6px;
  cursor: pointer;
  transition: all 0.12s;
}
.cb-clear:hover {
  color: var(--c-red-ink);
  background: var(--c-red-soft);
}

/* 右键菜单 */
.cb-ctx {
  position: fixed;
  z-index: 100;
  min-width: 160px;
  padding: 5px;
  background: var(--bg-card-solid);
  border-radius: 10px;
  box-shadow: var(--shadow-dock);
  border: 1px solid var(--border-soft);
  backdrop-filter: blur(18px);
  -webkit-backdrop-filter: blur(18px);
}
:global([data-theme="dark"] .cb-ctx) {
  background: rgba(30, 31, 44, 0.96);
}
.cb-ctx-item {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 7px 10px;
  border-radius: 6px;
  font-size: 0.75rem;
  color: var(--text-2);
  cursor: pointer;
}
.cb-ctx-item:hover {
  background: var(--bg-card-soft);
  color: var(--text-1);
}
.cb-ctx-item.danger {
  color: var(--c-red-ink);
}
.cb-ctx-item.danger:hover {
  background: var(--c-red-soft);
}
.cb-ctx-sep {
  height: 1px;
  background: var(--border-soft);
  margin: 4px 6px;
}

/* 图片预览 */
.cb-preview {
  position: fixed;
  inset: 0;
  z-index: 300;
  display: flex;
  align-items: center;
  justify-content: center;
  background: var(--scrim);
  padding: 16px;
}
.cb-preview-card {
  position: relative;
  max-width: 100%;
  max-height: 100%;
  display: flex;
  align-items: center;
  justify-content: center;
}
.cb-preview-img {
  max-width: 100%;
  max-height: calc(100vh - 32px);
  border-radius: 10px;
  box-shadow: var(--shadow-dock);
  object-fit: contain;
}
.cb-preview-close {
  position: absolute;
  top: 8px;
  right: 8px;
  width: 28px;
  height: 28px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  border: none;
  border-radius: 6px;
  background: rgba(0, 0, 0, 0.45);
  color: #fff;
  cursor: pointer;
  transition: background 0.12s;
}
.cb-preview-close:hover {
  background: rgba(0, 0, 0, 0.65);
}

/* Toast */
.cb-toasts {
  position: fixed;
  bottom: 14px;
  left: 50%;
  transform: translateX(-50%);
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 6px;
  z-index: 200;
  pointer-events: none;
}
.cb-toast {
  font-size: 0.75rem;
  font-weight: 500;
  color: var(--text-1);
  background: var(--bg-card-solid);
  border: 1px solid var(--border-soft);
  border-radius: 8px;
  padding: 7px 13px;
  box-shadow: var(--shadow-dock);
  backdrop-filter: blur(12px);
  -webkit-backdrop-filter: blur(12px);
}
:global([data-theme="dark"] .cb-toast) {
  background: rgba(30, 31, 44, 0.95);
}

.cb-fade-enter-active,
.cb-fade-leave-active {
  transition: opacity 0.12s ease-out;
}
.cb-fade-enter-from,
.cb-fade-leave-to {
  opacity: 0;
}
.cb-toast-enter-active,
.cb-toast-leave-active {
  transition: opacity 0.2s ease-out, transform 0.2s ease-out;
}
.cb-toast-enter-from,
.cb-toast-leave-to {
  opacity: 0;
  transform: translateY(8px);
}
</style>
