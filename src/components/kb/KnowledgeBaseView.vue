<script setup lang="ts">
// 知识库视图（docs/knowledge-base-builtin-plan.md §3 / §6 / §8）：
// 资料库（默认） / 文档详情 / 添加资料弹窗 / 检索测试弹窗。
// 问答统一在 AI 助手（这里只发 ask 事件让宿主切到 AI 助手并带 scope，不内嵌提问框）。
import { computed, inject, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import { getCurrentWebview } from '@tauri-apps/api/webview'
import { open as openDialog } from '@tauri-apps/plugin-dialog'
import {
  AlertCircle,
  BookOpen,
  Check,
  ChevronLeft,
  Clock,
  FileText,
  FolderInput,
  Globe,
  Library,
  Link2,
  Loader2,
  Pencil,
  Plus,
  RefreshCw,
  Search,
  Sparkles,
  Star,
  Trash2,
  Upload,
  X,
} from '@lucide/vue'
import AppSelect from '../AppSelect.vue'
import ConfirmDialog from '../ConfirmDialog.vue'
import KbRetrievalTest from './KbRetrievalTest.vue'
import { useFocusTrap } from '../../composables/useFocusTrap'
import { parseTimestamp } from '../../utils/time'
import {
  isTauri,
  tauriApi,
  type KbAddDuplicate,
  type KbAddResult,
  type KbChunk,
  type KbCollection,
  type KbDocument,
  type KbDocumentDetail,
  type KbImportableNote,
  type KbOverview,
  type KbScope,
  type KbVectorStatus,
} from '../../api/tauri'

const props = defineProps<{
  /** 从 AI 引用跳进来：{ documentId, chunkId?, nonce }（nonce 确保同文档重复跳转也触发） */
  openRequest?: { documentId: number; chunkId?: number | null; nonce: number } | null
}>()
const emit = defineEmits<{ (e: 'ask', scope: KbScope): void }>()

const showToast = inject<(msg: string, action?: { label: string; onClick: () => void }) => void>('showToast', () => {})

type LibFilter = 'all' | 'recent' | 'favorite' | 'uncategorized' | 'collection'
type AddTab = 'file' | 'url' | 'note'

const view = ref<'library' | 'doc'>('library')
const overview = ref<KbOverview | null>(null)
const collections = ref<KbCollection[]>([])
const documents = ref<KbDocument[]>([])
const vectorStatus = ref<KbVectorStatus | null>(null)
const loadingInitial = ref(true)
const loadingDocs = ref(false)

const activeFilter = ref<LibFilter>('all')
const activeCollectionId = ref<number | null>(null)
/** 资料列表多选（批量移动 / 批量删除） */
const selectedDocIds = ref<number[]>([])
const moveMenuOpen = ref(false)
function toggleDocSel(id: number) {
  selectedDocIds.value = selectedDocIds.value.includes(id)
    ? selectedDocIds.value.filter((x) => x !== id)
    : [...selectedDocIds.value, id]
}
const allVisibleSelected = computed(
  () => documents.value.length > 0 && documents.value.every((d) => selectedDocIds.value.includes(d.id)),
)
function toggleSelectAll() {
  selectedDocIds.value = allVisibleSelected.value ? [] : documents.value.map((d) => d.id)
}
const query = ref('')
const kind = ref<'all' | 'file' | 'url' | 'note'>('all')
const statusFilter = ref<string | null>(null)

const viewRoot = ref<HTMLElement | null>(null)
const detail = ref<KbDocumentDetail | null>(null)
const detailLoading = ref(false)
const focusChunkId = ref<number | null>(null)
const docActionBusy = ref('')

const testOpen = ref(false)

let unlistenKb: UnlistenFn | null = null
let unlistenDrop: UnlistenFn | null = null
let refreshTimer: number | undefined
let searchTimer: number | undefined
let docsSeq = 0

// ---------------- 时间 / 文案 ----------------
function relTime(v?: string | null): string {
  if (!v) return ''
  const t = parseTimestamp(v)
  if (!Number.isFinite(t)) return ''
  const diff = Math.max(0, Date.now() - t)
  if (diff < 60_000) return '刚刚'
  if (diff < 3_600_000) return `${Math.floor(diff / 60_000)} 分钟前`
  if (diff < 86_400_000) return `${Math.floor(diff / 3_600_000)} 小时前`
  if (diff < 172_800_000) return '昨天'
  if (diff < 30 * 86_400_000) return `${Math.floor(diff / 86_400_000)} 天前`
  const d = new Date(t)
  return `${d.getMonth() + 1} 月 ${d.getDate()} 日`
}

function formatBytes(n: number): string {
  if (!n || n < 0) return '0 B'
  if (n < 1024) return `${n} B`
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(n < 10240 ? 1 : 0)} KB`
  return `${(n / 1024 / 1024).toFixed(1)} MB`
}

function docTypeLabel(d: KbDocument): string {
  if (d.sourceKind === 'note') return '速记'
  if (d.sourceKind === 'url') return '网页'
  const e = (d.ext || '').toLowerCase()
  if (e === 'md' || e === 'markdown') return 'MD'
  if (e === 'txt') return 'TXT'
  if (e === 'docx') return 'DOCX'
  if (e === 'pdf') return 'PDF'
  if (e === 'html' || e === 'htm') return 'HTML'
  return (e || '文件').toUpperCase()
}
function docTileShort(d: KbDocument): string {
  if (d.sourceKind === 'note') return 'NOTE'
  if (d.sourceKind === 'url') return 'WEB'
  const e = (d.ext || '').toLowerCase()
  if (e === 'markdown') return 'MD'
  return (e || 'FILE').toUpperCase().slice(0, 4)
}
function docTypeClass(d: KbDocument): string {
  if (d.sourceKind === 'note') return 'note'
  if (d.sourceKind === 'url') return 'web'
  const e = (d.ext || '').toLowerCase()
  if (e === 'pdf') return 'pdf'
  if (e === 'docx') return 'doc'
  if (e === 'md' || e === 'markdown') return 'md'
  if (e === 'txt') return 'txt'
  return 'other'
}
function statusText(d: KbDocument): string {
  switch (d.status) {
    case 'ready': return '已索引'
    case 'queued': return '排队中'
    case 'parsing': return '解析中'
    case 'indexing': return '索引中'
    case 'needs_ocr': return '待 OCR'
    case 'failed': return '索引失败'
    default: return d.status
  }
}
function statusKind(d: KbDocument): string {
  if (d.status === 'ready') return 'ok'
  if (d.status === 'needs_ocr') return 'ocr'
  if (d.status === 'failed') return 'fail'
  return 'proc'
}
function inProgress(d: KbDocument): boolean {
  return d.status === 'queued' || d.status === 'parsing' || d.status === 'indexing'
}
function vectorBadge(d: KbDocument): string {
  if (d.status !== 'ready') return ''
  if (d.vectorState === 'ready') return '语义'
  if (d.vectorState === 'pending') return '向量化中'
  return '仅关键词'
}
function vectorStateLabel(s: string): string {
  switch (s) {
    case 'ready': return '语义已就绪'
    case 'pending': return '向量化中'
    case 'stale': return '需重新向量化'
    case 'failed': return '向量化失败'
    default: return '仅关键词（未向量化）'
  }
}
function contextStateLabel(s: string): string {
  switch (s) {
    case 'ready': return '已生成'
    case 'pending': return '生成中'
    case 'stale': return '需重新生成'
    case 'failed': return '生成失败'
    default: return '未生成'
  }
}
function sourceLine(d: KbDocument): string {
  if (d.sourceKind === 'url') return d.sourceUrl || '网页链接'
  if (d.sourceKind === 'note') return `来自速记${d.sourceNoteId ? ` #${d.sourceNoteId}` : ''}`
  return d.ext ? `${d.ext.toUpperCase()} 文件` : '文件'
}
function documentLocation(d: KbDocument, page: number | null, heading?: string): string {
  const parts: string[] = []
  if (page != null) parts.push(`第 ${page} 页`)
  if (heading?.trim()) parts.push(heading.trim())
  if (parts.length) return parts.join(' · ')
  return d.sourceKind === 'url' ? '网页正文' : '正文'
}

// ---------------- 统计 / 过滤 ----------------
const statusCounts = computed<Record<string, number>>(() => overview.value?.statusCounts ?? {})
const readyCount = computed(() => statusCounts.value.ready ?? 0)
const workingCount = computed(() => (statusCounts.value.queued ?? 0) + (statusCounts.value.parsing ?? 0) + (statusCounts.value.indexing ?? 0))
const needsOcrCount = computed(() => statusCounts.value.needs_ocr ?? 0)
const failedCount = computed(() => statusCounts.value.failed ?? 0)
const totalDocs = computed(() => overview.value?.docCount ?? 0)
const readyPercent = computed(() => (totalDocs.value > 0 ? Math.round((readyCount.value / totalDocs.value) * 100) : 0))
const uncategorizedCount = computed(() => {
  const assigned = collections.value.reduce((sum, c) => sum + (c.documentCount || 0), 0)
  return Math.max(0, totalDocs.value - assigned)
})
const filterTitle = computed(() => {
  if (activeFilter.value === 'recent') return '最近添加'
  if (activeFilter.value === 'favorite') return '收藏'
  if (activeFilter.value === 'uncategorized') return '未归类'
  if (activeFilter.value === 'collection') return collections.value.find((c) => c.id === activeCollectionId.value)?.name ?? '集合'
  return '全部资料'
})
const isEmptyLibrary = computed(() => totalDocs.value === 0 && collections.value.length === 0 && !query.value && kind.value === 'all' && !statusFilter.value)
const activeScope = computed<KbScope>(() => {
  if (activeFilter.value === 'collection' && activeCollectionId.value != null) return { kind: 'collection', id: activeCollectionId.value }
  // 筛选 / 搜索状态下「用 AI 助手提问」按当前所见资料范围（而不是全部资料）
  if (activeFilter.value !== 'all' || query.value.trim() || kind.value !== 'all' || statusFilter.value) {
    const ids = documents.value.map((d) => d.id)
    if (ids.length > 0) return { kind: 'documents', ids }
  }
  return { kind: 'all' }
})
const addCollectionOptions = computed(() => [
  { value: '', label: '未归类', group: '' },
  ...collections.value.map((c) => ({ value: String(c.id), label: c.name, group: '集合' })),
])

// ---------------- 读取 ----------------
async function refreshOverview() {
  if (!isTauri()) return
  try {
    overview.value = await tauriApi.kbOverview()
  } catch (e) {
    console.warn('读取知识库概览失败', e)
  }
}
async function refreshCollections() {
  if (!isTauri()) return
  try {
    collections.value = await tauriApi.kbCollectionsList()
    if (activeFilter.value === 'collection' && activeCollectionId.value != null && !collections.value.some((c) => c.id === activeCollectionId.value)) {
      activeFilter.value = 'all'
      activeCollectionId.value = null
    }
  } catch (e) {
    console.warn('读取知识库集合失败', e)
  }
}
const DOC_PAGE_SIZE = 200
const hasMoreDocs = ref(false)
let disposed = false
let detailSeq = 0

async function refreshDocs() {
  if (!isTauri()) return
  const seq = ++docsSeq
  loadingDocs.value = true
  try {
    const filter = activeFilter.value === 'recent' || activeFilter.value === 'favorite' || activeFilter.value === 'uncategorized' ? activeFilter.value : null
    const list = await tauriApi.kbDocumentsList({
      collectionId: activeFilter.value === 'collection' ? activeCollectionId.value : null,
      filter,
      kind: kind.value === 'all' ? null : kind.value,
      status: statusFilter.value,
      query: query.value.trim() || null,
      limit: DOC_PAGE_SIZE,
      offset: 0,
    })
    if (seq === docsSeq) {
      documents.value = list
      hasMoreDocs.value = list.length >= DOC_PAGE_SIZE
      // 列表变化（筛选 / 搜索 / 删除）后，清掉已不在列表里的选择
      selectedDocIds.value = selectedDocIds.value.filter((id) => list.some((d) => d.id === id))
      moveMenuOpen.value = false
    }
  } catch (e) {
    if (seq === docsSeq) showToast(`读取资料列表失败：${String(e)}`)
  } finally {
    if (seq === docsSeq) loadingDocs.value = false
  }
}
/** 加载下一批资料（分页累积；当前筛选不变） */
async function loadMoreDocs() {
  if (!isTauri() || loadingDocs.value || !hasMoreDocs.value) return
  const seq = ++docsSeq
  loadingDocs.value = true
  try {
    const filter = activeFilter.value === 'recent' || activeFilter.value === 'favorite' || activeFilter.value === 'uncategorized' ? activeFilter.value : null
    const list = await tauriApi.kbDocumentsList({
      collectionId: activeFilter.value === 'collection' ? activeCollectionId.value : null,
      filter,
      kind: kind.value === 'all' ? null : kind.value,
      status: statusFilter.value,
      query: query.value.trim() || null,
      limit: DOC_PAGE_SIZE,
      offset: documents.value.length,
    })
    if (seq !== docsSeq) return
    documents.value = [...documents.value, ...list]
    hasMoreDocs.value = list.length >= DOC_PAGE_SIZE
  } catch (e) {
    if (seq === docsSeq) showToast(`读取资料列表失败：${String(e)}`)
  } finally {
    if (seq === docsSeq) loadingDocs.value = false
  }
}
async function refreshStatusOnly() {
  if (!isTauri()) return
  try {
    vectorStatus.value = await tauriApi.kbVectorStatus()
  } catch {
    // 非关键状态
  }
}
async function refreshAll(silent = false) {
  if (!isTauri()) return
  try {
    await Promise.all([refreshOverview(), refreshCollections(), refreshDocs(), refreshStatusOnly()])
  } finally {
    if (!silent) loadingInitial.value = false
  }
}

function scheduleRefresh() {
  if (refreshTimer) window.clearTimeout(refreshTimer)
  refreshTimer = window.setTimeout(() => {
    void refreshAll(true)
    if (view.value === 'doc' && detail.value) void reloadDetail(detail.value.document.id, false)
  }, 260)
}

// ---------------- 资料库交互 ----------------
function pickFilter(f: LibFilter) {
  activeFilter.value = f
  if (f !== 'collection') activeCollectionId.value = null
  statusFilter.value = null
  void refreshDocs()
}
function pickCollection(c: KbCollection) {
  activeFilter.value = 'collection'
  activeCollectionId.value = c.id
  statusFilter.value = null
  void refreshDocs()
}
function onKind(v: 'all' | 'file' | 'url' | 'note') {
  kind.value = v
  void refreshDocs()
}
function onQueryInput() {
  if (searchTimer) window.clearTimeout(searchTimer)
  searchTimer = window.setTimeout(() => void refreshDocs(), 260)
}
/** 搜索框回车：清掉防抖定时器再立即刷新（避免 input 防抖与回车各发一次请求） */
function onSearchEnter() {
  if (searchTimer) {
    window.clearTimeout(searchTimer)
    searchTimer = undefined
  }
  void refreshDocs()
}
/** 批量移动菜单：点击菜单外关闭 */
function onDocMouseDown(e: MouseEvent) {
  if (!moveMenuOpen.value) return
  const t = e.target as HTMLElement | null
  if (t?.closest('.kb-batch-move')) return
  moveMenuOpen.value = false
}
function onStatusFilter(s: string | null) {
  statusFilter.value = statusFilter.value === s ? null : s
  void refreshDocs()
}
function clearLibraryFilters() {
  query.value = ''
  kind.value = 'all'
  statusFilter.value = null
  activeFilter.value = 'all'
  activeCollectionId.value = null
  void refreshDocs()
}
function emitAsk() {
  emit('ask', activeScope.value)
}
function openTest() {
  testOpen.value = true
}

// ---------------- 文档详情 ----------------
type ChunkGroup = { parent: KbChunk | null; chunks: KbChunk[] }
const chunkGroups = computed<ChunkGroup[]>(() => {
  const list = detail.value?.chunks ?? []
  if (!list.length) return []
  const hasParent = list.some((c) => c.isParent)
  if (!hasParent) return list.map((c) => ({ parent: null, chunks: [c] }))
  const groups: ChunkGroup[] = []
  const byParent = new Map<number, ChunkGroup>()
  // 单趟按 ord 顺序建组：父块先于其子块入库；短小节的单块保持原位置（不能被挪到所有父块之后）
  for (const c of list) {
    if (c.isParent) {
      const g: ChunkGroup = { parent: c, chunks: [] }
      groups.push(g)
      byParent.set(c.id, g)
    } else if (c.parentId != null) {
      let g = byParent.get(c.parentId)
      if (!g) {
        // 父块缺失（异常数据）：仍然按单块展示在当前位置
        g = { parent: null, chunks: [] }
        groups.push(g)
        byParent.set(c.parentId, g)
      }
      g.chunks.push(c)
    } else {
      groups.push({ parent: null, chunks: [c] })
    }
  }
  return groups.filter((g) => g.chunks.length > 0 || g.parent != null)
})
const totalChunksShown = computed(() => (detail.value?.chunks ?? []).filter((c) => !c.isParent).length)

function scrollToChunk(ID: number | null) {
  if (ID == null) return
  void nextTick(() => {
    window.requestAnimationFrame(() => {
      const root = viewRoot.value
      if (!root) return
      const el = root.querySelector<HTMLElement>(`[data-chunk-id="${ID}"]`)
      if (el) el.scrollIntoView({ block: 'center', behavior: 'smooth' })
    })
  })
}

async function reloadDetail(id: number, scroll = false) {
  const seq = ++detailSeq
  try {
    const d = await tauriApi.kbDocumentDetail(id)
    if (seq !== detailSeq) return
    detail.value = d
    if (scroll) scrollToChunk(focusChunkId.value)
    if (!scroll && focusChunkId.value != null && !d.chunks.some((c) => c.id === focusChunkId.value)) focusChunkId.value = null
  } catch (e) {
    if (seq !== detailSeq) return
    if (view.value === 'doc') {
      showToast(`读取资料详情失败：${String(e)}`)
      goBackToLibrary()
    }
  }
}

async function openDocument(id: number, chunkId?: number | null) {
  const seq = ++detailSeq
  view.value = 'doc'
  focusChunkId.value = chunkId ?? null
  detail.value = null
  detailLoading.value = true
  if (!isTauri()) {
    detailLoading.value = false
    return
  }
  try {
    const d = await tauriApi.kbDocumentDetail(id)
    if (seq !== detailSeq) return
    detail.value = d
    await nextTick()
    if (chunkId != null) scrollToChunk(chunkId)
  } catch (e) {
    if (seq !== detailSeq) return
    showToast(`读取资料详情失败：${String(e)}`)
    goBackToLibrary()
  } finally {
    if (seq === detailSeq) detailLoading.value = false
  }
}
function goBackToLibrary() {
  detailSeq++
  view.value = 'library'
  focusChunkId.value = null
  detail.value = null
  void refreshDocs()
}

async function revealDocument() {
  const d = detail.value?.document
  if (!d) return
  try {
    await tauriApi.kbRevealDocument(d.id)
  } catch (e) {
    showToast(String(e))
  }
}
async function toggleFavoriteDetail() {
  const d = detail.value?.document
  if (!d) return
  try {
    await tauriApi.kbSetFavorite(d.id, !d.isFavorite)
    d.isFavorite = !d.isFavorite
    documents.value = documents.value.map((x) => (x.id === d.id ? { ...x, isFavorite: d.isFavorite } : x))
    showToast(d.isFavorite ? '已收藏' : '已取消收藏')
  } catch (e) {
    showToast(String(e))
  }
}
async function toggleFavoriteRow(d: KbDocument, ev: Event) {
  ev.stopPropagation()
  try {
    await tauriApi.kbSetFavorite(d.id, !d.isFavorite)
    documents.value = documents.value.map((x) => (x.id === d.id ? { ...x, isFavorite: !d.isFavorite } : x))
    if (detail.value?.document.id === d.id) detail.value.document.isFavorite = !d.isFavorite
  } catch (e) {
    showToast(String(e))
  }
}
async function reindexDocument(d: KbDocument) {
  if (docActionBusy.value) return
  docActionBusy.value = 'reindex'
  try {
    await tauriApi.kbReindexDocument(d.id)
    showToast('已排队重新索引')
    await Promise.all([refreshAll(true), reloadDetail(d.id, false)])
  } catch (e) {
    showToast(String(e))
  } finally {
    docActionBusy.value = ''
  }
}
async function retryRow(d: KbDocument, ev: Event) {
  ev.stopPropagation()
  if (docActionBusy.value === `retry:${d.id}`) return
  docActionBusy.value = `retry:${d.id}`
  try {
    await tauriApi.kbRetryDocument(d.id)
    showToast('已重新排队索引')
    await refreshAll(true)
  } catch (e) {
    showToast(String(e))
  } finally {
    docActionBusy.value = ''
  }
}

// ---------------- 删除 / 确认 ----------------
interface ConfirmState {
  title: string
  message: string
  hint?: string
  confirmText: string
  tone?: 'default' | 'danger'
  action: () => Promise<void> | void
}
const confirmState = ref<ConfirmState | null>(null)
function askConfirm(st: ConfirmState) {
  confirmState.value = st
}
async function onConfirmYes() {
  const st = confirmState.value
  confirmState.value = null
  if (st) await st.action()
}
function confirmDeleteDocument(d: KbDocument) {
  askConfirm({
    title: '移出知识库',
    message: `确定把《${d.title}》移出知识库吗？`,
    hint: '会删除它的分块、向量与索引；原文件副本仅在没有任何资料引用时清理。原导入路径的文件不受影响。',
    confirmText: '移出',
    tone: 'danger',
    action: async () => {
      try {
        await tauriApi.kbDeleteDocument(d.id)
        showToast('已移出知识库')
        if (view.value === 'doc') goBackToLibrary()
        await refreshAll(true)
      } catch (e) {
        showToast(String(e))
      }
    },
  })
}
function confirmDeleteCollection(c: KbCollection) {
  askConfirm({
    title: '删除集合',
    message: `删除集合「${c.name}」？集合内的资料不会删除，只会变成未归类。`,
    confirmText: '删除集合',
    tone: 'danger',
    action: async () => {
      try {
        await tauriApi.kbCollectionDelete(c.id)
        if (activeCollectionId.value === c.id) {
          activeFilter.value = 'all'
          activeCollectionId.value = null
        }
        showToast('已删除集合，资料保留为未归类')
        await refreshAll(true)
      } catch (e) {
        showToast(String(e))
      }
    },
  })
}

/** 批量移出知识库（确认弹窗；会级联删除分块 / 向量 / 索引） */
function confirmBatchDelete() {
  const ids = selectedDocIds.value.slice()
  if (!ids.length) return
  askConfirm({
    title: '移出知识库',
    message: `确定把选中的 ${ids.length} 份资料移出知识库吗？`,
    hint: '会删除它们的分块、向量与索引；原文件副本仅在没有任何资料引用时清理。原导入路径的文件不受影响。',
    confirmText: '移出',
    tone: 'danger',
    action: async () => {
      try {
        const n = await tauriApi.kbDeleteDocuments(ids)
        selectedDocIds.value = []
        showToast(`已移出 ${n} 份资料`)
        await refreshAll(true)
      } catch (e) {
        showToast(String(e))
      }
    },
  })
}

const moveOptions = computed(() => [
  { value: '', label: '未归类' },
  ...collections.value.map((c) => ({ value: String(c.id), label: c.name })),
])
async function batchMove(v: string) {
  const ids = selectedDocIds.value.slice()
  if (!ids.length) return
  try {
    const n = await tauriApi.kbMoveDocuments(ids, v ? Number(v) : null)
    moveMenuOpen.value = false
    selectedDocIds.value = []
    showToast(`已移动 ${n} 份资料`)
    await refreshAll(true)
  } catch (e) {
    showToast(String(e))
  }
}

// ---------------- 集合编辑弹窗 ----------------
const collectionDialogOpen = ref(false)
const collectionEditingId = ref<number | null>(null)
const collectionName = ref('')
const collectionError = ref('')
const collectionBusy = ref(false)
const collectionModalRef = ref<HTMLElement | null>(null)
const collectionInputRef = ref<HTMLInputElement | null>(null)
useFocusTrap(collectionDialogOpen, collectionModalRef, collectionInputRef)
const collectionDialogTitle = computed(() => (collectionEditingId.value != null ? '重命名集合' : '新建集合'))
function openCreateCollection() {
  collectionEditingId.value = null
  collectionName.value = ''
  collectionError.value = ''
  collectionDialogOpen.value = true
}
function openRenameCollection(c: KbCollection, ev?: Event) {
  ev?.stopPropagation()
  collectionEditingId.value = c.id
  collectionName.value = c.name
  collectionError.value = ''
  collectionDialogOpen.value = true
}
function closeCollectionDialog() {
  if (collectionBusy.value) return
  collectionDialogOpen.value = false
}
async function submitCollection() {
  const name = collectionName.value.trim()
  if (!name) {
    collectionError.value = '集合名不能为空'
    return
  }
  if (collectionBusy.value) return
  collectionBusy.value = true
  collectionError.value = ''
  try {
    if (collectionEditingId.value != null) {
      await tauriApi.kbCollectionUpdate(collectionEditingId.value, name)
      showToast('集合已重命名')
    } else {
      await tauriApi.kbCollectionCreate(name)
      showToast('已新建集合')
    }
    collectionDialogOpen.value = false
    await refreshAll(true)
  } catch (e) {
    collectionError.value = String(e)
  } finally {
    collectionBusy.value = false
  }
}

// ---------------- 添加资料弹窗 ----------------
const addOpen = ref(false)
const addTab = ref<AddTab>('file')
const addPaths = ref<string[]>([])
const addUrl = ref('')
const addCollection = ref('')
const addBusy = ref(false)
const addErrors = ref<string[]>([])
const addDuplicates = ref<KbAddDuplicate[]>([])
const addModalRef = ref<HTMLElement | null>(null)
const addFileBtnRef = ref<HTMLElement | null>(null)
useFocusTrap(addOpen, addModalRef, addFileBtnRef)
const noteList = ref<KbImportableNote[]>([])
const noteSel = ref<number[]>([])
const noteSearch = ref('')
const noteLoading = ref(false)
const noteFiltered = computed(() => {
  const q = noteSearch.value.trim().toLowerCase()
  if (!q) return noteList.value
  return noteList.value.filter((n) => n.title.toLowerCase().includes(q) || n.snippet.toLowerCase().includes(q))
})
const addCanSubmit = computed(() => {
  if (addBusy.value) return false
  if (addTab.value === 'file') return addPaths.value.length > 0
  if (addTab.value === 'url') return addUrl.value.trim().length > 0
  return noteSel.value.length > 0
})

const SUPPORTED_EXT = ['md', 'markdown', 'txt', 'docx', 'pdf', 'html', 'htm']
function isSupportedPath(p: string): boolean {
  const m = p.toLowerCase().match(/\.([a-z0-9]+)$/)
  return !!m && SUPPORTED_EXT.includes(m[1])
}

function openAddDialog(tab: AddTab = 'file') {
  addTab.value = tab
  addPaths.value = []
  addUrl.value = ''
  // 默认归属左侧当前选中的集合；没选集合（全部 / 未归类 / 最近 / 收藏）时默认未归类
  addCollection.value =
    activeFilter.value === 'collection' && activeCollectionId.value != null ? String(activeCollectionId.value) : ''
  addErrors.value = []
  addDuplicates.value = []
  noteSel.value = []
  noteSearch.value = ''
  addOpen.value = true
  if (tab === 'note') void loadImportableNotes()
}
function closeAddDialog() {
  if (addBusy.value) return
  addOpen.value = false
}
async function switchAddTab(tab: AddTab) {
  addTab.value = tab
  addErrors.value = []
  addDuplicates.value = []
  if (tab === 'note' && noteList.value.length === 0 && !noteLoading.value) await loadImportableNotes()
}
async function loadImportableNotes() {
  if (!isTauri()) return
  noteLoading.value = true
  try {
    noteList.value = await tauriApi.kbImportableNotes()
  } catch (e) {
    addErrors.value = [`读取速记失败：${String(e)}`]
  } finally {
    noteLoading.value = false
  }
}
function toggleNote(id: number) {
  noteSel.value = noteSel.value.includes(id) ? noteSel.value.filter((x) => x !== id) : [...noteSel.value, id]
}
async function pickFiles() {
  if (!isTauri()) return
  try {
    const picked = await openDialog({
      multiple: true,
      filters: [{ name: '知识库资料', extensions: SUPPORTED_EXT }],
    })
    const arr = Array.isArray(picked) ? picked : picked ? [picked] : []
    const exist = new Set(addPaths.value)
    for (const p of arr) if (typeof p === 'string' && !exist.has(p)) {
      addPaths.value.push(p)
      exist.add(p)
    }
  } catch (e) {
    addErrors.value = [`选择文件失败：${String(e)}`]
  }
}
function removePendingPath(i: number) {
  addPaths.value = addPaths.value.filter((_, idx) => idx !== i)
}
function applyAddResult(res: KbAddResult, noun: string) {
  addErrors.value = res.errors.map((e) => `${e.source}：${e.error}`)
  addDuplicates.value = res.duplicates
  if (res.docIds.length > 0) {
    showToast(`已添加 ${res.docIds.length} ${noun}，正在后台索引`)
  }
  if (res.duplicates.length > 0 && res.docIds.length === 0 && res.errors.length === 0) {
    showToast(`已在知识库：${res.duplicates[0]?.title ?? `${noun}已存在`}`)
  }
  if (res.docIds.length > 0) void refreshAll(true)
}
async function submitAdd() {
  if (!addCanSubmit.value || addBusy.value) return
  addBusy.value = true
  addErrors.value = []
  addDuplicates.value = []
  const cid = addCollection.value ? Number(addCollection.value) : null
  try {
    if (addTab.value === 'file') {
      const res = await tauriApi.kbAddFiles(addPaths.value, cid)
      applyAddResult(res, '份资料')
      if (res.docIds.length > 0 && res.duplicates.length === 0 && res.errors.length === 0) addOpen.value = false
      else if (res.docIds.length > 0) {
        addPaths.value = []
      }
    } else if (addTab.value === 'url') {
      const res = await tauriApi.kbAddUrl(addUrl.value.trim(), cid)
      applyAddResult(res, '个网页')
      if (res.docIds.length > 0 && res.duplicates.length === 0 && res.errors.length === 0) addOpen.value = false
      else if (res.docIds.length > 0) addUrl.value = ''
    } else {
      const res = await tauriApi.kbAddNotes(noteSel.value, cid)
      applyAddResult(res, '篇速记')
      if (res.docIds.length > 0 && res.duplicates.length === 0 && res.errors.length === 0) addOpen.value = false
      else if (res.docIds.length > 0) noteSel.value = []
    }
  } catch (e) {
    addErrors.value = [String(e)]
  } finally {
    addBusy.value = false
  }
}
function openDuplicateFromDialog(d: KbAddDuplicate) {
  if (addBusy.value) return
  addOpen.value = false
  void openDocument(d.documentId)
}

// ---------------- 拖拽添加（只在知识库视图挂载期间接管） ----------------
const dragging = ref(false)
function onDroppedPaths(paths: string[]) {
  const ok = paths.filter((p) => typeof p === 'string' && isSupportedPath(p))
  if (!ok.length) {
    showToast('仅支持拖入 md / txt / docx / pdf / html 文件')
    return
  }
  if (!addOpen.value) openAddDialog('file')
  addTab.value = 'file'
  const exist = new Set(addPaths.value)
  for (const p of ok) if (!exist.has(p)) {
    addPaths.value.push(p)
    exist.add(p)
  }
  showToast('文件已加入待添加列表，确认集合后点「开始添加」')
}

// ---------------- 打开请求 / 生命周期 ----------------
watch(
  () => props.openRequest?.nonce,
  () => {
    const r = props.openRequest
    if (r) void openDocument(r.documentId, r.chunkId ?? null)
  },
  { immediate: true },
)
watch(addOpen, () => {
  addErrors.value = addOpen.value ? addErrors.value : []
})
watch(addTab, (t) => {
  if (t === 'note' && addOpen.value && noteList.value.length === 0 && !noteLoading.value) void loadImportableNotes()
})

function onGlobalKeydown(e: KeyboardEvent) {
  if (e.key !== 'Escape') return
  if (collectionDialogOpen.value) {
    e.stopPropagation()
    closeCollectionDialog()
  } else if (addOpen.value) {
    e.stopPropagation()
    closeAddDialog()
  }
}

onMounted(async () => {
  disposed = false
  window.addEventListener('keydown', onGlobalKeydown, true)
  document.addEventListener('mousedown', onDocMouseDown)
  if (!isTauri()) {
    loadingInitial.value = false
    return
  }
  await refreshAll(false)
  if (disposed) return
  // 注册在 await 之后：卸载可能已发生（切走视图），disposed 兜底把新监听立刻释放，避免泄漏
  const unKb = await listen('kb-changed', () => scheduleRefresh())
  if (disposed) {
    unKb()
    return
  }
  unlistenKb = unKb
  try {
    const unDrop = await getCurrentWebview().onDragDropEvent((event) => {
      const ev = event.payload
      switch (ev.type) {
        case 'enter':
          if (ev.paths?.length) dragging.value = true
          break
        case 'leave':
          dragging.value = false
          break
        case 'drop':
          dragging.value = false
          if (ev.paths?.length) onDroppedPaths(ev.paths)
          break
        default:
          break
      }
    })
    if (disposed) unDrop()
    else unlistenDrop = unDrop
  } catch {
    // 某些平台/预览环境不支持拖放事件
  }
})

onBeforeUnmount(() => {
  disposed = true
  window.removeEventListener('keydown', onGlobalKeydown, true)
  document.removeEventListener('mousedown', onDocMouseDown)
  if (refreshTimer) window.clearTimeout(refreshTimer)
  if (searchTimer) window.clearTimeout(searchTimer)
  unlistenKb?.()
  unlistenDrop?.()
})

// expose（组件外部通过 ref 可调用；index.vue 目前通过 openRequest 做跳转）
defineExpose({
  openDocument,
  goBackToLibrary,
  refresh: () => refreshAll(true),
})
</script>

<template>
  <section ref="viewRoot" class="kb-view" aria-label="知识库">
    <!-- ==================== 资料库 ==================== -->
    <div v-if="view === 'library'" class="kb-lib">
      <header class="kb-head">
        <div class="kb-head-title">
          <h1>知识库</h1>
          <p class="kb-sub">
            <span>{{ totalDocs }} 份资料</span>
            <i>·</i>
            <span>{{ overview?.chunkCount ?? 0 }} 个片段</span>
            <i>·</i>
            <span>{{ overview?.lastIndexedAt ? `上次索引 ${relTime(overview.lastIndexedAt)}` : '还没有索引' }}</span>
            <span v-if="vectorStatus?.hybridAvailable" class="kb-mode-chip">混合检索</span>
            <span v-else-if="vectorStatus?.configured && vectorStatus?.ready" class="kb-mode-chip kw">关键词检索</span>
          </p>
        </div>
        <div class="kb-head-actions">
          <label class="kb-search">
            <Search :size="14" :stroke-width="2" aria-hidden="true" />
            <input v-model="query" type="search" placeholder="搜索资料标题…" aria-label="搜索资料" @input="onQueryInput" @keydown.enter="onSearchEnter" />
          </label>
          <button type="button" class="kb-btn ghost" title="检索测试（不调用生成模型、不花 AI 额度）" @click="openTest">
            <Search :size="13" />
            检索测试
          </button>
          <button type="button" class="kb-btn ghost" title="打开 AI 助手并自动开启知识库开关" @click="emitAsk">
            <Sparkles :size="13" />
            用 AI 助手提问
          </button>
          <button type="button" class="kb-btn primary" @click="openAddDialog('file')">
            <Plus :size="14" :stroke-width="2.4" />
            添加资料
          </button>
        </div>
      </header>

      <div class="kb-cols">
        <aside class="kb-side" aria-label="资料范围与索引状态">
          <button type="button" class="kb-filter" :class="{ on: activeFilter === 'all' }" @click="pickFilter('all')">
            <Library :size="14" aria-hidden="true" /><span>全部资料</span><em>{{ totalDocs }}</em>
          </button>
          <button type="button" class="kb-filter" :class="{ on: activeFilter === 'recent' }" @click="pickFilter('recent')">
            <Clock :size="14" aria-hidden="true" /><span>最近添加</span>
          </button>
          <button type="button" class="kb-filter" :class="{ on: activeFilter === 'favorite' }" @click="pickFilter('favorite')">
            <Star :size="14" aria-hidden="true" /><span>收藏</span>
          </button>
          <div class="kb-side-label">
            <span>集合</span>
            <button type="button" class="kb-side-new" title="新建集合" @click="openCreateCollection">
              <Plus :size="12" /> 新建
            </button>
          </div>
          <div v-for="c in collections" :key="c.id" class="kb-coll-row">
            <button type="button" class="kb-filter kb-coll-main" :class="{ on: activeFilter === 'collection' && activeCollectionId === c.id }" @click="pickCollection(c)">
              <i class="kb-coll-dot" :style="{ background: c.color || 'var(--brand-500)' }"></i>
              <span>{{ c.name }}</span><em>{{ c.documentCount }}</em>
            </button>
            <span class="kb-coll-ops">
              <button type="button" title="重命名集合" aria-label="重命名集合" @click="openRenameCollection(c, $event)"><Pencil :size="11" /></button>
              <button type="button" title="删除集合" aria-label="删除集合" @click.stop="confirmDeleteCollection(c)"><Trash2 :size="11" /></button>
            </span>
          </div>
          <button type="button" class="kb-filter kb-uncat" :class="{ on: activeFilter === 'uncategorized' }" @click="pickFilter('uncategorized')">
            <i class="kb-coll-dot" style="background: var(--c-gray-ink)"></i><span>未归类</span><em>{{ uncategorizedCount }}</em>
          </button>

          <div class="kb-index-card">
            <div class="kb-index-title">
              <span>索引状态</span>
              <span>{{ readyCount }} / {{ totalDocs }} 已就绪</span>
            </div>
            <div class="kb-index-bar"><i :style="{ width: readyPercent + '%' }"></i></div>
            <div v-if="workingCount > 0" class="kb-index-row proc">
              <Loader2 :size="12" class="kb-spin" /> <span>正在处理 {{ workingCount }} 份…</span>
              <button type="button" @click="onStatusFilter(null)">查看</button>
            </div>
            <button v-if="needsOcrCount > 0" type="button" class="kb-index-row ocr" :class="{ on: statusFilter === 'needs_ocr' }" @click="onStatusFilter('needs_ocr')">
              <AlertCircle :size="12" /> <span>{{ needsOcrCount }} 份待 OCR</span><b>查看</b>
            </button>
            <button v-if="failedCount > 0" type="button" class="kb-index-row bad" :class="{ on: statusFilter === 'failed' }" @click="onStatusFilter('failed')">
              <AlertCircle :size="12" /> <span>{{ failedCount }} 份索引失败</span><b>查看</b>
            </button>
            <p v-if="totalDocs === 0" class="kb-index-empty">还没有资料；添加后会在这里显示索引状态。</p>
          </div>
        </aside>

        <section class="kb-main" aria-label="资料列表">
          <div class="kb-toolbar">
            <div class="kb-chips" role="group" aria-label="资料类型">
              <button v-for="k in ([['all', '全部'], ['file', '文件'], ['url', '网页'], ['note', '速记']] as const)" :key="k[0]" type="button" class="kb-chip" :class="{ on: kind === k[0] }" @click="onKind(k[0])">{{ k[1] }}</button>
            </div>
            <span class="kb-toolbar-spacer"></span>
            <span class="kb-toolbar-title">{{ filterTitle }}<template v-if="query.trim()"> · 搜索“{{ query.trim() }}”</template></span>
            <button v-if="statusFilter" type="button" class="kb-status-chip" title="清除状态筛选" @click="onStatusFilter(statusFilter)">
              {{ statusFilter === 'needs_ocr' ? '待 OCR' : statusFilter === 'failed' ? '索引失败' : statusFilter }} <X :size="11" />
            </button>
            <button v-if="query || kind !== 'all' || statusFilter || activeFilter !== 'all'" type="button" class="kb-clear-btn" @click="clearLibraryFilters">清除筛选</button>
          </div>

          <div v-if="selectedDocIds.length" class="kb-batch-bar">
            <label class="kb-batch-all">
              <input type="checkbox" :checked="allVisibleSelected" @change="toggleSelectAll" /> 全选
            </label>
            <span class="kb-batch-count">已选 {{ selectedDocIds.length }} 份</span>
            <span class="kb-toolbar-spacer"></span>
            <div class="kb-batch-move">
              <button type="button" class="kb-btn ghost" @click="moveMenuOpen = !moveMenuOpen">
                <FolderInput :size="13" /> 移动到集合
              </button>
              <div v-if="moveMenuOpen" class="kb-move-menu" role="menu">
                <button v-for="o in moveOptions" :key="o.value" type="button" class="kb-move-item" @click="batchMove(o.value)">{{ o.label }}</button>
              </div>
            </div>
            <button type="button" class="kb-btn ghost danger" @click="confirmBatchDelete"><Trash2 :size="13" /> 删除</button>
          </div>

          <div class="kb-doc-list" :aria-busy="loadingDocs">
            <div v-if="loadingInitial" class="kb-empty">
              <Loader2 :size="22" class="kb-spin" />
              <p>正在加载知识库…</p>
            </div>
            <div v-else-if="isEmptyLibrary" class="kb-empty kb-empty-hero">
              <Library :size="34" :stroke-width="1.4" />
              <h2>把常用资料收进知识库</h2>
              <p>导入 PDF、Word、Markdown、TXT 或网页，然后用 AI 助手检索并带引用回答。<br />也可以从速记里选几篇快照进来；问答统一在 AI 助手。</p>
              <button type="button" class="kb-btn primary" @click="openAddDialog('file')"><Plus :size="14" />添加第一份资料</button>
            </div>
            <div v-else-if="documents.length === 0" class="kb-empty">
              <Search :size="24" :stroke-width="1.4" />
              <p>没有符合条件的资料</p>
              <button type="button" class="kb-btn ghost" @click="clearLibraryFilters">清除筛选</button>
            </div>
            <template v-else>
              <div
                v-for="d in documents"
                :key="d.id"
                class="kb-doc-row"
                role="button"
                tabindex="0"
                @click="openDocument(d.id)"
                @keydown.enter="openDocument(d.id)"
              >
                <input type="checkbox" class="kb-row-check" :checked="selectedDocIds.includes(d.id)" :aria-label="`选择 ${d.title}`" @click.stop @change="toggleDocSel(d.id)" />
                <span class="kb-tile" :class="'t-' + docTypeClass(d)">{{ docTileShort(d) }}</span>
                <span class="kb-doc-info">
                  <span class="kb-doc-name">{{ d.title }}</span>
                  <span class="kb-doc-detail">
                    <span>{{ d.collectionName || '未归类' }}</span>
                    <i>·</i>
                    <span>{{ d.ext ? d.ext.toUpperCase() : sourceLine(d) }}</span>
                    <template v-if="d.pageCount != null"><i>·</i><span>{{ d.pageCount }} 页</span></template>
                    <template v-if="d.status === 'ready'"><i>·</i><span>{{ d.chunkCount }} 个片段</span></template>
                    <template v-if="d.sourceKind === 'url' && d.sourceUrl"><i>·</i><span class="kb-doc-src">{{ d.sourceUrl }}</span></template>
                  </span>
                  <span v-if="d.status === 'failed' && d.error" class="kb-doc-error" :title="d.error">{{ d.error }}</span>
                  <span v-else-if="d.status === 'needs_ocr'" class="kb-doc-error soft">扫描件，无文本层；待 OCR（未进入检索）</span>
                  <span v-else-if="d.status === 'ready' && d.error" class="kb-doc-error soft">{{ d.error }}</span>
                </span>
                <span class="kb-doc-side">
                  <span class="kb-doc-status" :class="'s-' + statusKind(d)">
                    <i class="kb-dot"></i>{{ statusText(d) }}<template v-if="inProgress(d)"> {{ d.progress }}%</template>
                  </span>
                  <span v-if="vectorBadge(d)" class="kb-vector-badge" :class="d.vectorState === 'ready' ? 'semantic' : ''">{{ vectorBadge(d) }}</span>
                  <span class="kb-doc-when">{{ relTime(d.status === 'ready' ? d.updatedAt : d.createdAt) }}</span>
                  <button type="button" class="kb-row-ask" title="问这份资料" aria-label="问这份资料" @click.stop="emit('ask', { kind: 'document', id: d.id })">
                    <Sparkles :size="13" />
                  </button>
                  <button type="button" class="kb-row-star" :class="{ on: d.isFavorite }" :title="d.isFavorite ? '取消收藏' : '收藏'" :aria-label="d.isFavorite ? '取消收藏' : '收藏'" @click="toggleFavoriteRow(d, $event)">
                    <Star :size="13" :fill="d.isFavorite ? 'currentColor' : 'none'" />
                  </button>
                  <button v-if="d.status === 'failed' || d.status === 'needs_ocr'" type="button" class="kb-row-retry" @click="retryRow(d, $event)">重试</button>
                </span>
              </div>
            </template>
            <div v-if="hasMoreDocs && !loadingInitial" class="kb-more">
              <button type="button" class="kb-btn ghost" :disabled="loadingDocs" @click="loadMoreDocs">
                {{ loadingDocs ? '加载中…' : `加载更多（已显示 ${documents.length} 份）` }}
              </button>
            </div>
          </div>
          <div class="kb-drop-hint">
            <Upload :size="13" aria-hidden="true" />
            <span>把 <b>PDF、Word、Markdown、TXT、HTML</b> 拖进窗口，或点「添加资料」粘贴一个网址</span>
          </div>
        </section>
      </div>
    </div>

    <!-- ==================== 文档详情 ==================== -->
    <div v-else class="kb-doc-wrap">
      <div class="kb-doc-topbar">
        <button type="button" class="kb-btn ghost" @click="goBackToLibrary"><ChevronLeft :size="14" />资料库</button>
        <span class="kb-breadcrumb">{{ detail?.document.collectionName || '未归类' }}<template v-if="detail"> / {{ detail.document.title }}</template></span>
        <span class="kb-toolbar-spacer"></span>
        <template v-if="detail">
          <button type="button" class="kb-btn ghost" :disabled="!!docActionBusy" @click="reindexDocument(detail.document)"><RefreshCw :size="13" />重新索引</button>
          <button type="button" class="kb-btn ghost" :class="{ starred: detail.document.isFavorite }" @click="toggleFavoriteDetail">
            <Star :size="13" :fill="detail.document.isFavorite ? 'currentColor' : 'none'" />{{ detail.document.isFavorite ? '已收藏' : '收藏' }}
          </button>
          <button type="button" class="kb-btn ghost danger" :disabled="!!docActionBusy" @click="confirmDeleteDocument(detail.document)"><Trash2 :size="13" />移出知识库</button>
        </template>
      </div>

      <div v-if="detailLoading" class="kb-empty"><Loader2 :size="22" class="kb-spin" /><p>正在读取资料…</p></div>
      <div v-else-if="!detail" class="kb-empty"><p>资料不存在或已被移出知识库。</p><button type="button" class="kb-btn ghost" @click="goBackToLibrary">返回资料库</button></div>
      <template v-else>
        <div class="kb-doc-hero">
          <span class="kb-tile big" :class="'t-' + docTypeClass(detail.document)">{{ docTileShort(detail.document) }}</span>
          <div class="kb-doc-hero-info">
            <h1>{{ detail.document.title }}</h1>
            <div class="kb-doc-hero-meta">
              <span class="kb-doc-status" :class="'s-' + statusKind(detail.document)"><i class="kb-dot"></i>{{ statusText(detail.document) }}</span>
              <template v-if="inProgress(detail.document)"><span>{{ detail.document.progress }}%</span></template>
              <i>·</i><span>{{ docTypeLabel(detail.document) }}</span>
              <template v-if="detail.document.pageCount != null"><i>·</i><span>{{ detail.document.pageCount }} 页</span></template>
              <i>·</i><span>{{ detail.document.chunkCount }} 个片段</span>
              <i>·</i><span>{{ formatBytes(detail.document.sizeBytes) }}</span>
              <i>·</i><span>加入于 {{ relTime(detail.document.createdAt) }}</span>
            </div>
            <div v-if="detail.document.status === 'failed'" class="kb-doc-hero-error">
              <AlertCircle :size="13" /> {{ detail.document.error || '索引失败' }}
              <button type="button" class="kb-inline-link" @click="reindexDocument(detail.document)">重试</button>
            </div>
            <div v-else-if="detail.document.status === 'needs_ocr'" class="kb-doc-hero-error soft">
              <AlertCircle :size="13" /> 这份 PDF 没有可提取的文字层（扫描件）；待 OCR，不进入检索。
            </div>
            <div v-else-if="detail.document.status === 'ready' && detail.document.error" class="kb-doc-hero-error soft">
              <AlertCircle :size="13" /> {{ detail.document.error }}
            </div>
          </div>
        </div>

        <div class="kb-doc-cols">
          <div class="kb-doc-main">
            <div class="kb-chunks-head">
              <span class="kb-chunks-title">解析结果</span>
              <span class="kb-chunks-hint">按原文顺序 · {{ totalChunksShown }} 个可检索片段{{ chunkGroups.some((g) => g.parent) ? ' · 已按父段分组' : '' }}</span>
            </div>
            <div v-if="!chunkGroups.length" class="kb-empty small">
              <p>这份资料还没有片段。{{ detail.document.status === 'needs_ocr' ? '需要 OCR 后才能检索。' : inProgress(detail.document) ? '正在后台解析，稍后会刷新。' : '可以点「重新索引」重试。' }}</p>
            </div>
            <div v-else class="kb-chunk-groups">
              <template v-for="(g, gi) in chunkGroups" :key="g.parent?.id ?? g.chunks[0]?.id ?? gi">
                <details v-if="g.parent" class="kb-parent-group">
                  <summary>
                    <span>父段上下文</span>
                    <span class="kb-parent-meta">{{ g.chunks.length }} 个子块 · {{ g.parent.charLen }} 字</span>
                  </summary>
                  <div class="kb-parent-text">{{ g.parent.text }}</div>
                </details>
                <div
                  v-for="c in g.chunks"
                  :key="c.id"
                  class="kb-chunk"
                  :class="{ cited: focusChunkId === c.id, 'has-parent': !!g.parent }"
                  :data-chunk-id="c.id"
                >
                  <span class="kb-chunk-no">{{ String(c.ord + 1).padStart(2, '0') }}</span>
                  <div class="kb-chunk-body">
                    <div class="kb-chunk-meta">
                      <span class="kb-chunk-loc">{{ documentLocation(detail.document, c.page, c.heading) }}</span>
                      <span v-if="c.contextPrefix" class="kb-chunk-tag" title="生成上下文前缀（只用于检索，展示用原文）">含上下文前缀</span>
                      <span v-if="focusChunkId === c.id" class="kb-cited-badge">被回答引用</span>
                    </div>
                    <p class="kb-chunk-text">{{ c.text }}</p>
                    <div class="kb-chunk-id">#{{ c.id }}</div>
                  </div>
                </div>
              </template>
            </div>
          </div>

          <aside class="kb-doc-aside">
            <div class="kb-side-card">
              <div class="kb-side-h">资料信息</div>
              <dl class="kb-kv">
                <dt>来源</dt><dd :title="detail.document.sourceKind === 'url' ? detail.document.sourceUrl : docTypeLabel(detail.document)">{{ detail.document.sourceKind === 'url' ? detail.document.sourceUrl : sourceLine(detail.document) }}</dd>
                <dt>类型</dt><dd>{{ docTypeLabel(detail.document) }}<template v-if="detail.document.pageCount != null"> · {{ detail.document.pageCount }} 页</template></dd>
                <dt>大小</dt><dd>{{ formatBytes(detail.document.sizeBytes) }}</dd>
                <dt>片段</dt><dd>{{ detail.document.chunkCount }} 个</dd>
                <dt>集合</dt><dd>{{ detail.document.collectionName || '未归类' }}</dd>
                <dt>加入</dt><dd>{{ relTime(detail.document.createdAt) }}</dd>
                <dt>更新</dt><dd>{{ relTime(detail.document.updatedAt) }}</dd>
                <dt>向量</dt><dd>{{ vectorStateLabel(detail.document.vectorState) }}<template v-if="detail.document.vectorError">：{{ detail.document.vectorError }}</template></dd>
                <dt>上下文</dt><dd>{{ contextStateLabel(detail.document.contextState) }}<template v-if="detail.document.contextError">：{{ detail.document.contextError }}</template></dd>
              </dl>
              <button type="button" class="kb-btn ghost kb-reveal-btn" title="在系统文件管理器中显示原文件副本（数据根 kb/files）" @click="revealDocument">
                在文件夹中显示
              </button>
            </div>
            <div class="kb-side-card kb-ask-card">
              <div class="kb-side-h"><Sparkles :size="13" />问这份资料</div>
              <p class="kb-ask-tip">打开 AI 助手并开启「知识库」开关，范围只限定在这一份资料；回答会带可点引用，并跳回这里的对应片段。</p>
              <button type="button" class="kb-btn primary kb-ask-btn" @click="emit('ask', { kind: 'document', id: detail.document.id })">
                <Sparkles :size="13" />问这份资料
              </button>
            </div>
          </aside>
        </div>
      </template>
    </div>

    <!-- ==================== 添加资料弹窗 ==================== -->
    <Teleport to="body">
      <div v-if="addOpen" class="kb-modal-mask" @mousedown.self="closeAddDialog">
        <div ref="addModalRef" class="kb-modal kb-add-modal" role="dialog" aria-modal="true" aria-label="添加资料">
          <header class="kb-modal-head">
            <h2>添加资料</h2>
            <button type="button" class="kb-modal-x" aria-label="关闭添加资料" :disabled="addBusy" @click="closeAddDialog"><X :size="17" /></button>
          </header>
          <div class="kb-add-tabs" role="tablist" aria-label="添加方式">
            <button type="button" role="tab" :aria-selected="addTab === 'file'" class="kb-add-tab" :class="{ on: addTab === 'file' }" @click="switchAddTab('file')"><FileText :size="14" />文件</button>
            <button type="button" role="tab" :aria-selected="addTab === 'url'" class="kb-add-tab" :class="{ on: addTab === 'url' }" @click="switchAddTab('url')"><Globe :size="14" />网页链接</button>
            <button type="button" role="tab" :aria-selected="addTab === 'note'" class="kb-add-tab" :class="{ on: addTab === 'note' }" @click="switchAddTab('note')"><BookOpen :size="14" />从速记选择</button>
          </div>

          <div class="kb-add-body">
            <!-- 文件 -->
            <template v-if="addTab === 'file'">
              <div class="kb-upload-box">
                <Upload :size="24" :stroke-width="1.6" />
                <p><b>把文件拖到这个窗口</b>，或点下面的按钮选择（可多选）</p>
                <p class="kb-upload-hint">支持 Markdown、TXT、DOCX、有文字层的 PDF、HTML；单文件 ≤ 100 MB。不支持的 .doc / .xls / .ppt 与扫描图片不会静默跳过。</p>
                <button ref="addFileBtnRef" type="button" class="kb-btn ghost" :disabled="addBusy" @click="pickFiles"><Plus :size="13" />选择文件</button>
              </div>
              <div v-if="addPaths.length" class="kb-picked-list">
                <div class="kb-picked-title">已选择 {{ addPaths.length }} 个文件</div>
                <div v-for="(p, i) in addPaths" :key="p" class="kb-picked-row">
                  <FileText :size="13" />
                  <span :title="p">{{ p }}</span>
                  <button type="button" aria-label="移除这个文件" :disabled="addBusy" @click="removePendingPath(i)"><X :size="12" /></button>
                </div>
              </div>
              <p v-else class="kb-add-note">还没有选择文件。</p>
            </template>

            <!-- 网页 -->
            <template v-else-if="addTab === 'url'">
              <label class="kb-add-label">
                <span>网页链接</span>
                <div class="kb-url-row">
                  <Link2 :size="14" />
                  <input v-model="addUrl" type="url" placeholder="https://example.com/article" aria-label="网页链接" :disabled="addBusy" @keydown.enter.prevent="submitAdd" />
                </div>
                <small>宿主会抓取静态页面的正文与标题并保存一份快照；需要登录或依赖脚本渲染的页面抓不到正文，会明确报错，不假装成功。</small>
              </label>
            </template>

            <!-- 速记 -->
            <template v-else>
              <div class="kb-note-tools">
                <label class="kb-note-search"><Search :size="13" /><input v-model="noteSearch" type="search" placeholder="搜索速记标题 / 内容" aria-label="搜索速记" /></label>
                <span>已选 {{ noteSel.length }} 篇</span>
              </div>
              <div v-if="noteLoading" class="kb-add-note"><Loader2 :size="14" class="kb-spin" /> 正在读取速记…</div>
              <div v-else-if="noteFiltered.length === 0" class="kb-add-note">没有可导入的文本速记（回收站与表格笔记不在列表里）。</div>
              <div v-else class="kb-note-list">
                <label v-for="n in noteFiltered" :key="n.id" class="kb-note-row">
                  <input type="checkbox" :checked="noteSel.includes(n.id)" :disabled="addBusy" @change="toggleNote(n.id)" />
                  <span class="kb-note-info">
                    <b>{{ n.title || '未命名速记' }}</b>
                    <small>{{ n.snippet || '（空白笔记）' }}</small>
                  </span>
                  <span class="kb-note-when">{{ relTime(n.updatedAt) }}</span>
                </label>
              </div>
              <p class="kb-add-note">导入的是当前内容的快照，不会自动跟随以后对速记的修改。</p>
            </template>

            <!-- 结果 / 错误 / 重复 -->
            <div v-if="addErrors.length" class="kb-add-errors" role="alert">
              <div class="kb-add-errors-title"><AlertCircle :size="13" />以下项目没有添加成功</div>
              <ul><li v-for="(e, i) in addErrors" :key="i">{{ e }}</li></ul>
            </div>
            <div v-if="addDuplicates.length" class="kb-add-dupes">
              <div class="kb-add-errors-title"><Check :size="13" />已在知识库，未重复解析</div>
              <div v-for="d in addDuplicates" :key="d.documentId" class="kb-add-dupe-row">
                <span>《{{ d.title }}》<small>{{ d.source }}</small></span>
                <button type="button" class="kb-inline-link" @click="openDuplicateFromDialog(d)">打开这份资料</button>
              </div>
            </div>
          </div>

          <footer class="kb-modal-foot">
            <label class="kb-collection-pick">
              <span>添加到集合</span>
              <AppSelect
                :model-value="addCollection"
                :options="addCollectionOptions"
                :menu-min-width="180"
                :disabled="addBusy"
                aria-label="添加到集合"
                @update:model-value="(v: string) => (addCollection = v)"
              />
            </label>
            <span class="kb-toolbar-spacer"></span>
            <button type="button" class="kb-btn ghost" :disabled="addBusy" @click="closeAddDialog">取消</button>
            <button type="button" class="kb-btn primary" :disabled="!addCanSubmit" @click="submitAdd">
              <Loader2 v-if="addBusy" :size="13" class="kb-spin" />
              {{ addTab === 'file' ? '开始添加' : addTab === 'url' ? '抓取并添加' : '添加到知识库' }}
            </button>
          </footer>
        </div>
      </div>
    </Teleport>

    <!-- ==================== 集合弹窗 ==================== -->
    <Teleport to="body">
      <div v-if="collectionDialogOpen" class="kb-modal-mask" @mousedown.self="closeCollectionDialog">
        <div ref="collectionModalRef" class="kb-modal kb-coll-modal" role="dialog" aria-modal="true" :aria-label="collectionDialogTitle">
          <header class="kb-modal-head">
            <h2>{{ collectionDialogTitle }}</h2>
            <button type="button" class="kb-modal-x" aria-label="关闭集合弹窗" :disabled="collectionBusy" @click="closeCollectionDialog"><X :size="17" /></button>
          </header>
          <div class="kb-coll-body">
            <label class="kb-add-label">
              <span>集合名</span>
              <input ref="collectionInputRef" v-model="collectionName" class="field-input" maxlength="80" placeholder="如：产品与设计" @keydown.enter.prevent="submitCollection" />
            </label>
            <p v-if="collectionError" class="kb-coll-error">{{ collectionError }}</p>
            <p class="kb-add-note">集合只有一层，一份资料只属于一个集合；不选集合 = 未归类。</p>
          </div>
          <footer class="kb-modal-foot">
            <span class="kb-toolbar-spacer"></span>
            <button type="button" class="kb-btn ghost" :disabled="collectionBusy" @click="closeCollectionDialog">取消</button>
            <button type="button" class="kb-btn primary" :disabled="collectionBusy" @click="submitCollection">{{ collectionEditingId != null ? '保存' : '创建' }}</button>
          </footer>
        </div>
      </div>
    </Teleport>

    <!-- ==================== 检索测试 ==================== -->
    <KbRetrievalTest
      v-if="testOpen"
      :collections="collections"
      :default-collection-id="activeFilter === 'collection' ? activeCollectionId : null"
      @close="testOpen = false"
      @open-doc="(docId: number, chunkId: number) => { testOpen = false; openDocument(docId, chunkId) }"
    />

    <!-- ==================== 拖拽提示 ==================== -->
    <Teleport to="body">
      <div v-if="dragging" class="kb-drop-overlay" aria-hidden="true">
        <div class="kb-drop-card">
          <Upload :size="34" :stroke-width="1.5" />
          <strong>松手，加入知识库</strong>
          <span>支持 Markdown、TXT、DOCX、PDF（有文字层）、HTML</span>
        </div>
      </div>
    </Teleport>

    <!-- ==================== 全局确认 ==================== -->
    <ConfirmDialog
      :visible="confirmState !== null"
      :title="confirmState?.title ?? ''"
      :message="confirmState?.message ?? ''"
      :hint="confirmState?.hint ?? ''"
      :confirm-text="confirmState?.confirmText ?? '确认'"
      :tone="confirmState?.tone ?? 'danger'"
      @confirm="onConfirmYes"
      @cancel="confirmState = null"
    />
  </section>
</template>

<style scoped>
.kb-view { height: 100%; min-height: 0; display: flex; flex-direction: column; overflow: hidden; padding: 0 20px 20px 0; box-sizing: border-box; }
.kb-lib, .kb-doc-wrap { height: 100%; min-height: 0; display: flex; flex-direction: column; overflow: hidden; }
.kb-head { display: flex; align-items: flex-start; justify-content: space-between; gap: 16px; padding: 18px 2px 14px; flex-wrap: wrap; }
.kb-head-title { min-width: 220px; }
.kb-head-title h1 { margin: 0; font-size: 22px; font-weight: 650; letter-spacing: -0.01em; color: var(--text-1); }
.kb-sub { margin: 5px 0 0; display: flex; align-items: center; flex-wrap: wrap; gap: 6px; font-size: 12px; color: var(--text-3); }
.kb-sub i { font-style: normal; opacity: .6; }
.kb-mode-chip { display: inline-flex; align-items: center; height: 20px; padding: 0 7px; border-radius: 999px; font-size: 11px; font-weight: 600; background: var(--brand-50); color: var(--brand-600); margin-left: 4px; }
.kb-mode-chip.kw { background: var(--bg-card-soft); color: var(--text-2); font-weight: 500; }
.kb-head-actions { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }
.kb-search { display: flex; align-items: center; gap: 6px; width: 210px; height: 34px; padding: 0 10px; border: 1px solid var(--border-soft); border-radius: 9px; background: var(--input-bg); color: var(--text-3); }
.kb-search:focus-within { border-color: var(--brand-500); box-shadow: var(--shadow-focus); }
.kb-search input { flex: 1; min-width: 0; border: none; outline: none; background: transparent; color: var(--text-1); font-size: 12.5px; }
.kb-search input::placeholder { color: var(--text-4); }
.kb-btn { display: inline-flex; align-items: center; justify-content: center; gap: 5px; height: 33px; padding: 0 12px; border-radius: 9px; border: 1px solid var(--border-soft); background: var(--bg-card-soft); color: var(--text-1); font-size: 12.5px; cursor: pointer; white-space: nowrap; }
.kb-btn:hover:not(:disabled) { border-color: var(--brand-500); color: var(--brand-500); }
.kb-btn:active:not(:disabled) { transform: scale(0.97); }
.kb-btn:disabled { opacity: .5; cursor: default; }
.kb-btn.primary { background: var(--brand-500); border-color: var(--brand-500); color: var(--text-on-accent); font-weight: 600; }
.kb-btn.primary:hover:not(:disabled) { background: var(--brand-600); border-color: var(--brand-600); color: var(--text-on-accent); }
.kb-btn.ghost { background: transparent; }
.kb-btn.ghost.starred { color: var(--c-yellow-ink); }
.kb-btn.danger:hover:not(:disabled) { border-color: var(--c-red-ink); color: var(--c-red-ink); }
.kb-cols { flex: 1; min-height: 0; display: grid; grid-template-columns: 226px minmax(0, 1fr); gap: 16px; }
.kb-side { min-height: 0; overflow-y: auto; padding: 10px 9px; border-radius: var(--radius-lg); background: var(--frost-surface); box-shadow: var(--shadow-card), var(--frost-edge); display: flex; flex-direction: column; gap: 2px; }
.kb-filter { width: 100%; display: flex; align-items: center; gap: 8px; min-height: 32px; padding: 5px 8px; border: none; border-radius: 8px; background: transparent; color: var(--text-2); font-size: 12.5px; text-align: left; cursor: pointer; }
.kb-filter:hover { background: var(--bg-card-soft); color: var(--text-1); }
.kb-filter.on { background: var(--brand-50); color: var(--brand-600); font-weight: 600; }
.kb-filter span { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.kb-filter em { font-style: normal; flex: none; font-size: 11px; color: var(--text-3); font-variant-numeric: tabular-nums; }
.kb-filter.on em { color: var(--brand-600); }
.kb-filter svg { flex: none; opacity: .85; }
.kb-side-label { display: flex; align-items: center; justify-content: space-between; margin: 13px 6px 3px; font-size: 11px; font-weight: 600; letter-spacing: .03em; color: var(--text-3); }
.kb-side-new { display: inline-flex; align-items: center; gap: 3px; border: none; background: transparent; color: var(--brand-500); font-size: 11px; cursor: pointer; padding: 2px 3px; border-radius: 5px; }
.kb-side-new:hover { background: var(--brand-50); }
.kb-coll-row { position: relative; display: flex; align-items: center; gap: 2px; }
.kb-coll-main { flex: 1; min-width: 0; }
.kb-coll-dot { flex: none; width: 8px; height: 8px; border-radius: 50%; margin: 0 3px; box-shadow: 0 0 0 2px color-mix(in srgb, currentColor 10%, transparent); }
.kb-coll-ops { position: absolute; right: 2px; top: 50%; transform: translateY(-50%); display: inline-flex; align-items: center; gap: 1px; opacity: 0; transition: opacity .15s; background: var(--bg-card-soft); border-radius: 6px; padding: 0 2px; }
.kb-coll-row:hover .kb-coll-ops, .kb-coll-row:focus-within .kb-coll-ops { opacity: 1; }
.kb-coll-ops button { display: inline-flex; align-items: center; justify-content: center; width: 21px; height: 23px; border: none; border-radius: 5px; background: transparent; color: var(--text-3); cursor: pointer; }
.kb-coll-ops button:hover { background: var(--bg-card-soft); color: var(--text-1); }
.kb-coll-row:hover .kb-coll-main em, .kb-coll-row:focus-within .kb-coll-main em { visibility: hidden; }
.kb-uncat { margin-top: 1px; }
.kb-index-card { margin-top: auto; padding: 10px 8px 6px; border-top: 1px solid var(--border-soft); display: flex; flex-direction: column; gap: 6px; }
.kb-index-title { display: flex; justify-content: space-between; gap: 6px; font-size: 11.5px; color: var(--text-2); font-weight: 600; }
.kb-index-title span:last-child { font-weight: 400; color: var(--text-3); font-size: 11px; }
.kb-index-bar { height: 5px; border-radius: 99px; background: var(--bg-card-soft); overflow: hidden; }
.kb-index-bar i { display: block; height: 100%; border-radius: inherit; background: var(--brand-500); transition: width .3s ease; }
.kb-index-row { display: flex; align-items: center; gap: 6px; width: 100%; padding: 4px 5px; border: none; border-radius: 6px; background: transparent; font-size: 11.5px; text-align: left; color: var(--text-2); cursor: pointer; }
.kb-index-row span { flex: 1; min-width: 0; }
.kb-index-row b { font-weight: 500; font-size: 11px; color: var(--brand-500); }
.kb-index-row:hover, .kb-index-row.on { background: var(--bg-card-soft); }
.kb-index-row.ocr { color: var(--c-orange-ink); }
.kb-index-row.bad { color: var(--c-red-ink); }
.kb-index-row.proc { cursor: default; color: var(--brand-600); }
.kb-index-empty { margin: 2px 0 0; font-size: 11px; line-height: 1.55; color: var(--text-3); }
.kb-main { min-width: 0; min-height: 0; display: flex; flex-direction: column; overflow: hidden; border-radius: var(--radius-lg); background: var(--frost-surface); box-shadow: var(--shadow-card), var(--frost-edge); }
.kb-toolbar { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; padding: 11px 14px 9px; border-bottom: 1px solid var(--border-soft); }
.kb-chips { display: inline-flex; align-items: center; gap: 5px; }
.kb-chip { height: 26px; padding: 0 10px; border-radius: 999px; border: 1px solid transparent; background: transparent; color: var(--text-2); font-size: 12px; cursor: pointer; }
.kb-chip:hover { background: var(--bg-card-soft); }
.kb-chip.on { background: var(--brand-50); color: var(--brand-600); border-color: var(--brand-glow); font-weight: 600; }
.kb-toolbar-spacer { flex: 1; }
.kb-toolbar-title { font-size: 11.5px; color: var(--text-3); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; max-width: 280px; }
.kb-status-chip { display: inline-flex; align-items: center; gap: 4px; height: 23px; padding: 0 8px; border-radius: 999px; border: 1px solid var(--border-soft); background: var(--bg-card-soft); color: var(--text-2); font-size: 11px; cursor: pointer; }
.kb-clear-btn { border: none; background: transparent; color: var(--brand-500); font-size: 11.5px; cursor: pointer; padding: 2px 4px; }
.kb-clear-btn:hover { text-decoration: underline; }
.kb-doc-list { flex: 1; min-height: 0; overflow-y: auto; padding: 4px 10px 8px; }
.kb-more { display: flex; justify-content: center; padding: 8px 0 4px; }
.kb-doc-row { display: flex; align-items: center; gap: 11px; min-height: 62px; padding: 9px 8px; border-radius: 10px; cursor: pointer; outline: none; }
.kb-doc-row + .kb-doc-row { border-top: 1px solid color-mix(in srgb, var(--border-soft) 72%, transparent); }
.kb-doc-row:hover, .kb-doc-row:focus-visible { background: var(--bg-card-soft); border-color: transparent; }
.kb-doc-row:focus-visible { box-shadow: var(--shadow-focus); }
.kb-tile { flex: none; width: 38px; height: 38px; display: inline-flex; align-items: center; justify-content: center; border-radius: 10px; font-size: 10.5px; font-weight: 700; letter-spacing: .02em; background: var(--c-blue-soft); color: var(--c-blue-ink); }
.kb-tile.big { width: 58px; height: 58px; border-radius: 14px; font-size: 15px; }
.kb-tile.t-pdf { background: var(--c-red-soft); color: var(--c-red-ink); }
.kb-tile.t-doc { background: var(--c-blue-soft); color: var(--c-blue-ink); }
.kb-tile.t-md { background: var(--c-purple-soft); color: var(--c-purple-ink); }
.kb-tile.t-txt { background: var(--c-gray-soft); color: var(--c-gray-ink); }
.kb-tile.t-web { background: var(--c-green-soft); color: var(--c-green-ink); }
.kb-tile.t-note { background: var(--c-orange-soft); color: var(--c-orange-ink); }
.kb-tile.t-other { background: var(--c-gray-soft); color: var(--c-gray-ink); }
.kb-doc-info { flex: 1; min-width: 0; display: flex; flex-direction: column; gap: 3px; }
.kb-doc-name { font-size: 13px; font-weight: 600; color: var(--text-1); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.kb-doc-detail { display: flex; align-items: center; flex-wrap: wrap; gap: 5px; font-size: 11.5px; color: var(--text-3); min-width: 0; }
.kb-doc-detail i { font-style: normal; opacity: .55; }
.kb-doc-src { max-width: 220px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.kb-doc-error { font-size: 11px; color: var(--c-red-ink); line-height: 1.45; overflow: hidden; display: -webkit-box; -webkit-line-clamp: 1; -webkit-box-orient: vertical; }
.kb-doc-error.soft { color: var(--text-3); }
.kb-doc-side { flex: none; display: flex; align-items: center; gap: 8px; padding-left: 4px; }
.kb-doc-status { display: inline-flex; align-items: center; gap: 5px; font-size: 11.5px; white-space: nowrap; }
.kb-dot { width: 6px; height: 6px; border-radius: 50%; background: currentColor; display: inline-block; }
.kb-doc-status.s-ok { color: var(--c-green-ink); }
.kb-doc-status.s-ocr { color: var(--c-orange-ink); }
.kb-doc-status.s-fail { color: var(--c-red-ink); }
.kb-doc-status.s-proc { color: var(--brand-600); }
.kb-vector-badge { display: inline-flex; align-items: center; height: 19px; padding: 0 6px; border-radius: 5px; font-size: 10.5px; color: var(--text-3); background: var(--bg-card-soft); white-space: nowrap; }
.kb-vector-badge.semantic { color: var(--brand-600); background: var(--brand-50); }
.kb-doc-when { font-size: 11px; color: var(--text-3); white-space: nowrap; min-width: 48px; text-align: right; }
.kb-row-star { display: inline-flex; align-items: center; justify-content: center; width: 24px; height: 24px; border: none; border-radius: 6px; background: transparent; color: var(--text-3); cursor: pointer; }
.kb-row-star:hover { background: var(--bg-card-soft); color: var(--c-yellow-ink); }
.kb-row-star.on { color: var(--c-yellow-ink); }
.kb-row-ask { display: inline-flex; align-items: center; justify-content: center; width: 24px; height: 24px; border: none; border-radius: 6px; background: transparent; color: var(--text-3); cursor: pointer; }
.kb-row-ask:hover { background: var(--brand-50); color: var(--brand-500); }
.kb-row-check { flex: none; width: 14px; height: 14px; accent-color: var(--brand-500); cursor: pointer; margin-right: 2px; }
.kb-batch-bar { display: flex; align-items: center; gap: 8px; padding: 4px 2px; font-size: 12px; color: var(--text-2); }
.kb-batch-all { display: inline-flex; align-items: center; gap: 4px; cursor: pointer; }
.kb-batch-count { color: var(--text-3); }
.kb-batch-move { position: relative; }
.kb-move-menu { position: absolute; right: 0; top: 100%; margin-top: 4px; z-index: 20; min-width: 160px; max-height: 240px; overflow-y: auto; padding: 4px; background: var(--bg-card-solid); border: 1px solid var(--border-soft); border-radius: 8px; box-shadow: var(--shadow-dock); }
.kb-move-item { display: block; width: 100%; text-align: left; padding: 6px 8px; border: none; border-radius: 6px; background: transparent; color: var(--text-2); font-size: 12px; cursor: pointer; }
.kb-move-item:hover { background: var(--bg-card-soft); color: var(--text-1); }
.kb-row-retry { border: none; background: transparent; color: var(--brand-500); font-size: 11px; cursor: pointer; padding: 2px 3px; }
.kb-row-retry:hover { text-decoration: underline; }
.kb-drop-hint { display: flex; align-items: center; justify-content: center; gap: 7px; padding: 9px 16px; border-top: 1px solid var(--border-soft); font-size: 11.5px; color: var(--text-3); text-align: center; }
.kb-drop-hint b { font-weight: 500; color: var(--text-2); }
.kb-empty { flex: 1; display: flex; flex-direction: column; align-items: center; justify-content: center; gap: 9px; padding: 36px 20px; text-align: center; color: var(--text-3); font-size: 12.5px; }
.kb-empty p { margin: 0; line-height: 1.7; }
.kb-empty h2 { margin: 4px 0 0; font-size: 16px; font-weight: 650; color: var(--text-1); }
.kb-empty-hero p { max-width: 500px; }
.kb-empty.small { min-height: 130px; padding: 22px; }
.kb-spin { animation: kb-spin 1s linear infinite; }
@keyframes kb-spin { to { transform: rotate(360deg); } }

/* ---- 文档详情 ---- */
.kb-doc-wrap { overflow-y: auto; padding-bottom: 8px; }
.kb-doc-topbar { display: flex; align-items: center; gap: 10px; padding: 14px 0 10px; flex-wrap: wrap; }
.kb-breadcrumb { font-size: 11.5px; color: var(--text-3); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; max-width: 460px; }
.kb-doc-hero { display: flex; align-items: flex-start; gap: 14px; padding: 6px 4px 16px; }
.kb-doc-hero-info { min-width: 0; }
.kb-doc-hero h1 { margin: 0; font-size: 21px; font-weight: 650; letter-spacing: -0.01em; color: var(--text-1); line-height: 1.4; overflow-wrap: anywhere; }
.kb-doc-hero-meta { display: flex; align-items: center; flex-wrap: wrap; gap: 6px; margin-top: 7px; font-size: 12px; color: var(--text-3); }
.kb-doc-hero-meta i { font-style: normal; opacity: .55; }
.kb-doc-hero-error { display: flex; align-items: flex-start; gap: 6px; margin-top: 9px; font-size: 12px; line-height: 1.55; color: var(--c-red-ink); }
.kb-doc-hero-error.soft { color: var(--text-3); }
.kb-inline-link { border: none; background: transparent; color: var(--brand-500); font-size: 12px; cursor: pointer; padding: 0 2px; margin-left: 4px; }
.kb-inline-link:hover { text-decoration: underline; }
.kb-doc-cols { display: grid; grid-template-columns: minmax(0, 1fr) 268px; gap: 16px; align-items: start; }
.kb-doc-main { min-width: 0; border-radius: var(--radius-lg); background: var(--frost-surface); box-shadow: var(--shadow-card), var(--frost-edge); padding: 14px 16px 18px; }
.kb-chunks-head { display: flex; align-items: baseline; gap: 10px; flex-wrap: wrap; padding-bottom: 10px; border-bottom: 1px solid var(--border-soft); }
.kb-chunks-title { font-size: 14px; font-weight: 650; color: var(--text-1); }
.kb-chunks-hint { font-size: 11.5px; color: var(--text-3); }
.kb-chunk-groups { display: flex; flex-direction: column; gap: 0; }
.kb-chunk { display: flex; gap: 10px; padding: 14px 4px; border-bottom: 1px solid color-mix(in srgb, var(--border-soft) 70%, transparent); border-radius: 8px; }
.kb-chunk:last-child { border-bottom: none; }
.kb-chunk.cited { background: color-mix(in srgb, var(--brand-50) 75%, transparent); box-shadow: inset 3px 0 0 var(--brand-500); padding-left: 10px; }
.kb-chunk.has-parent { padding-left: 12px; }
.kb-chunk.cited.has-parent { padding-left: 10px; }
.kb-chunk-no { flex: none; width: 26px; padding-top: 2px; font-size: 11.5px; font-weight: 700; color: var(--brand-500); font-variant-numeric: tabular-nums; opacity: .85; }
.kb-chunk-body { flex: 1; min-width: 0; }
.kb-chunk-meta { display: flex; align-items: center; gap: 7px; flex-wrap: wrap; margin-bottom: 5px; }
.kb-chunk-loc { font-size: 11.5px; color: var(--text-3); }
.kb-chunk-tag { display: inline-flex; align-items: center; height: 18px; padding: 0 6px; border-radius: 4px; background: var(--bg-card-soft); color: var(--text-3); font-size: 10.5px; }
.kb-cited-badge { display: inline-flex; align-items: center; height: 19px; padding: 0 7px; border-radius: 999px; background: var(--brand-50); color: var(--brand-600); font-size: 10.5px; font-weight: 600; }
.kb-chunk-text { margin: 0; white-space: pre-wrap; overflow-wrap: anywhere; font-size: 13px; line-height: 1.8; color: var(--text-1); }
.kb-chunk-id { margin-top: 4px; font-size: 10px; color: var(--text-3); font-family: ui-monospace, SFMono-Regular, Consolas, monospace; opacity: .65; }
.kb-parent-group { margin: 10px 0 0; border: 1px dashed var(--border-soft); border-radius: 9px; background: var(--bg-card-soft); padding: 7px 10px; }
.kb-parent-group summary { display: flex; justify-content: space-between; gap: 10px; cursor: pointer; font-size: 11.5px; color: var(--brand-600); user-select: none; }
.kb-parent-meta { color: var(--text-3); font-weight: 400; }
.kb-parent-text { margin-top: 8px; white-space: pre-wrap; overflow-wrap: anywhere; font-size: 12.5px; line-height: 1.75; color: var(--text-2); padding: 8px 10px; border-left: 2px solid var(--brand-500); background: color-mix(in srgb, var(--bg-card-soft) 50%, transparent); border-radius: 0 6px 6px 0; }
.kb-doc-aside { display: flex; flex-direction: column; gap: 12px; }
.kb-side-card { border-radius: var(--radius-lg); background: var(--frost-surface); box-shadow: var(--shadow-card), var(--frost-edge); padding: 13px 14px; }
.kb-side-h { display: flex; align-items: center; gap: 5px; font-size: 13px; font-weight: 650; color: var(--text-1); margin-bottom: 9px; }
.kb-kv { display: grid; grid-template-columns: 48px minmax(0, 1fr); gap: 7px 8px; margin: 0; font-size: 11.5px; line-height: 1.5; }
.kb-kv dt { color: var(--text-3); margin: 0; }
.kb-kv dd { color: var(--text-2); margin: 0; overflow-wrap: anywhere; }
.kb-reveal-btn { margin-top: 10px; width: 100%; height: 31px; font-size: 12px; }
.kb-ask-card { border: 1px solid var(--brand-glow); background: color-mix(in srgb, var(--bg-card) 88%, var(--brand-50)); }
.kb-ask-tip { margin: 0 0 10px; font-size: 12px; line-height: 1.65; color: var(--text-3); }
.kb-ask-btn { width: 100%; }

/* ---- 弹窗 ---- */
.kb-modal-mask { position: fixed; inset: 0; z-index: 170; background: var(--scrim); display: flex; align-items: flex-start; justify-content: center; padding: 6vh 18px 24px; overflow-y: auto; }
.kb-modal { width: min(620px, 100%); max-height: 88vh; display: flex; flex-direction: column; background: var(--popover-bg); border: 1px solid var(--popover-border); border-radius: var(--popover-radius); box-shadow: var(--popover-shadow); -webkit-backdrop-filter: var(--popover-filter); backdrop-filter: var(--popover-filter); overflow: hidden; }
.kb-coll-modal { width: min(430px, 100%); }
.kb-modal-head { display: flex; align-items: center; justify-content: space-between; gap: 12px; padding: 16px 18px 12px; border-bottom: 1px solid var(--border-soft); }
.kb-modal-head h2 { margin: 0; font-size: 16px; font-weight: 650; color: var(--text-1); }
.kb-modal-x { flex: none; width: 30px; height: 30px; border: none; border-radius: 8px; background: transparent; color: var(--text-2); cursor: pointer; display: inline-flex; align-items: center; justify-content: center; }
.kb-modal-x:hover:not(:disabled) { background: var(--bg-card-soft); color: var(--text-1); }
.kb-modal-x:disabled { opacity: .4; cursor: default; }
.kb-add-tabs { display: flex; align-items: center; gap: 4px; padding: 10px 18px 0; border-bottom: 1px solid var(--border-soft); }
.kb-add-tab { display: inline-flex; align-items: center; gap: 5px; height: 34px; padding: 0 12px; margin-bottom: -1px; border: none; border-bottom: 2px solid transparent; background: transparent; color: var(--text-3); font-size: 12.5px; cursor: pointer; }
.kb-add-tab:hover { color: var(--text-1); }
.kb-add-tab.on { color: var(--brand-600); border-bottom-color: var(--brand-500); font-weight: 600; }
.kb-add-body { padding: 14px 18px 4px; overflow-y: auto; min-height: 180px; display: flex; flex-direction: column; gap: 10px; }
.kb-upload-box { display: flex; flex-direction: column; align-items: center; gap: 7px; padding: 22px 16px; border: 1px dashed var(--border-strong); border-radius: 12px; background: color-mix(in srgb, var(--bg-card-soft) 62%, transparent); color: var(--text-3); text-align: center; }
.kb-upload-box p { margin: 0; font-size: 12.5px; line-height: 1.55; }
.kb-upload-box p b { color: var(--text-2); font-weight: 600; }
.kb-upload-hint { font-size: 11.5px !important; max-width: 480px; color: var(--text-3); }
.kb-upload-box .kb-btn { margin-top: 4px; }
.kb-picked-list { border: 1px solid var(--border-soft); border-radius: 10px; padding: 8px 10px; display: flex; flex-direction: column; gap: 4px; }
.kb-picked-title { font-size: 11.5px; color: var(--text-3); margin-bottom: 2px; }
.kb-picked-row { display: flex; align-items: center; gap: 6px; min-height: 25px; font-size: 12px; color: var(--text-2); }
.kb-picked-row span { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.kb-picked-row button { border: none; background: transparent; color: var(--text-3); cursor: pointer; padding: 2px; border-radius: 4px; display: inline-flex; }
.kb-picked-row button:hover { background: var(--bg-card-soft); color: var(--text-1); }
.kb-add-note { margin: 0; font-size: 11.5px; line-height: 1.65; color: var(--text-3); }
.kb-add-label { display: flex; flex-direction: column; gap: 5px; font-size: 12px; color: var(--text-2); }
.kb-add-label small { font-size: 11.5px; color: var(--text-3); line-height: 1.6; }
.kb-url-row { display: flex; align-items: center; gap: 7px; height: 36px; padding: 0 10px; border: 1px solid var(--border-soft); border-radius: 9px; background: var(--input-bg); color: var(--text-3); }
.kb-url-row:focus-within { border-color: var(--brand-500); box-shadow: var(--shadow-focus); }
.kb-url-row input { flex: 1; min-width: 0; border: none; outline: none; background: transparent; color: var(--text-1); font-size: 12.5px; }
.kb-note-tools { display: flex; align-items: center; gap: 10px; justify-content: space-between; font-size: 12px; color: var(--text-3); }
.kb-note-search { display: flex; align-items: center; gap: 6px; flex: 1; height: 32px; padding: 0 9px; border: 1px solid var(--border-soft); border-radius: 8px; background: var(--input-bg); color: var(--text-3); }
.kb-note-search input { flex: 1; min-width: 0; border: none; outline: none; background: transparent; color: var(--text-1); font-size: 12px; }
.kb-note-list { display: flex; flex-direction: column; gap: 3px; max-height: 280px; overflow-y: auto; border: 1px solid var(--border-soft); border-radius: 10px; padding: 5px; }
.kb-note-row { display: flex; align-items: flex-start; gap: 8px; padding: 7px 8px; border-radius: 7px; cursor: pointer; }
.kb-note-row:hover { background: var(--bg-card-soft); }
.kb-note-row input { margin-top: 3px; accent-color: var(--brand-500); }
.kb-note-info { flex: 1; min-width: 0; display: flex; flex-direction: column; gap: 2px; }
.kb-note-info b { font-size: 12.5px; font-weight: 600; color: var(--text-1); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.kb-note-info small { font-size: 11.5px; color: var(--text-3); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.kb-note-when { flex: none; font-size: 11px; color: var(--text-3); padding-top: 1px; }
.kb-add-errors, .kb-add-dupes { border-radius: 9px; padding: 8px 10px; font-size: 12px; line-height: 1.6; }
.kb-add-errors { border: 1px solid color-mix(in srgb, var(--c-red-ink) 30%, var(--border-soft)); background: color-mix(in srgb, var(--c-red-soft) 22%, transparent); color: var(--c-red-ink); }
.kb-add-dupes { border: 1px dashed var(--border-strong); background: var(--bg-card-soft); color: var(--text-2); }
.kb-add-errors-title { display: flex; align-items: center; gap: 5px; font-weight: 600; margin-bottom: 3px; }
.kb-add-errors ul { margin: 0; padding-left: 18px; }
.kb-add-dupe-row { display: flex; align-items: center; justify-content: space-between; gap: 10px; padding: 3px 0; }
.kb-add-dupe-row small { display: block; color: var(--text-3); font-size: 11px; overflow-wrap: anywhere; }
.kb-modal-foot { display: flex; align-items: center; gap: 9px; padding: 12px 18px 14px; border-top: 1px solid var(--border-soft); flex-wrap: wrap; }
.kb-collection-pick { display: flex; align-items: center; gap: 7px; font-size: 12px; color: var(--text-2); }
.kb-collection-pick :deep(.app-select) { min-width: 160px; }
.kb-coll-body { padding: 15px 18px 5px; display: flex; flex-direction: column; gap: 8px; }
.kb-coll-error { margin: 0; font-size: 12px; color: var(--c-red-ink); }
.kb-drop-overlay { position: fixed; inset: 0; z-index: 200; pointer-events: none; background: color-mix(in srgb, var(--scrim) 78%, transparent); display: flex; align-items: center; justify-content: center; }
.kb-drop-card { display: flex; flex-direction: column; align-items: center; gap: 9px; padding: 34px 46px; border-radius: 18px; border: 2px dashed var(--brand-500); background: var(--bg-card-solid, var(--bg-card)); color: var(--brand-600); box-shadow: var(--shadow-card); }
.kb-drop-card strong { font-size: 17px; }
.kb-drop-card span { font-size: 12.5px; color: var(--text-3); }
@media (max-width: 1040px) {
  .kb-cols { grid-template-columns: 194px minmax(0, 1fr); gap: 10px; }
  .kb-doc-cols { grid-template-columns: minmax(0, 1fr) 230px; gap: 10px; }
  .kb-doc-side .kb-doc-when { display: none; }
  .kb-head-actions .kb-search { width: 170px; }
}
@media (max-width: 820px) {
  .kb-cols { grid-template-columns: minmax(0, 1fr); }
  .kb-side { max-height: 260px; }
  .kb-index-card { margin-top: 8px; }
  .kb-doc-cols { grid-template-columns: minmax(0, 1fr); }
  .kb-doc-side { gap: 4px; }
  .kb-doc-side .kb-vector-badge { display: none; }
  .kb-head-actions { width: 100%; }
  .kb-search { flex: 1; width: auto; min-width: 150px; }
}
@media (max-width: 640px) {
  .kb-view { padding: 0 0 10px 0; }
  .kb-head { padding-top: 12px; }
  .kb-toolbar-title { display: none; }
  .kb-doc-side .kb-doc-when { display: none; }
}
</style>
