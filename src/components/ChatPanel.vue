<script setup lang="ts">
import { computed, inject, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { marked, Renderer } from 'marked'
import DOMPurify from 'dompurify'
import { emit as emitTauri, listen, type UnlistenFn } from '@tauri-apps/api/event'
import { convertFileSrc } from '@tauri-apps/api/core'
import { open as openDialog } from '@tauri-apps/plugin-dialog'
import { ArrowUp, BookmarkPlus, BookOpen, Check, ChevronDown, Circle, CircleCheck, CircleDot, CircleOff, Copy, FileOutput, FilePen, FilePlus, FileText, FileX, Files, MessageSquare, PanelRightClose, Plus, Settings2, Shield, Square, X, Zap } from '@lucide/vue'
import { PLATFORM_ENTRY_NAME, isPlatformModel, isTauri, tauriApi, type AccountStatus, type AgentApprovalAsk, type AppConfig, type ChatAttachment, type ChatMessage, type ChatModelConfig, type ChatSession, type ChatStreamEvent, type ChatTask, type FileChange, type KbCollection, type KbDocument, type KbResolvedChunk, type KbScope, type KbVectorStatus, type Workspace } from '../api/tauri'
import { extractKbCitationIds, replaceKbCitations } from '../utils/kbCite'
import { artifactsTitle, artifactsTotals, groupTurns, restoreCards, turnStatusText, type TurnGroup, type TurnMeta } from '../utils/chatTurns'
import { parseTimestamp } from '../utils/time'
import AppSelect from './AppSelect.vue'
import KbScopeSwitcher from './KbScopeSwitcher.vue'
import ModelSelector from './ModelSelector.vue'
import WorkspaceSwitcher from './WorkspaceSwitcher.vue'

const props = defineProps<{
  side?: 'left' | 'right' | 'top' | 'bottom'
  /** dock = 主窗内嵌抽屉（默认）；window = 独立窗口内嵌（尺寸交给窗口缩放、关闭按钮语义变化）；
   *  view = 侧栏「AI 助手」视图内嵌（会话切换交给视图左栏，本组件隐藏新建/切换入口） */
  mode?: 'dock' | 'window' | 'view'
}>()

const emit = defineEmits<{
  (e: 'toggle'): void
  (e: 'open-model-settings'): void
  (e: 'open-account-settings'): void
  (e: 'resized', width: number, height: number): void
  (e: 'open-kb-citation', payload: { documentId: number; chunkId: number }): void
}>()

const showToast = inject<(msg: string, action?: { label: string; onClick: () => void }) => void>(
  'showToast',
  () => {},
)

// 独立窗口形态：不调 getChatPanel/setChatPanel（那两个只管主窗抽屉尺寸），
// 拖拽手柄隐藏（缩放交给窗口边缘），头部收起钮变成关闭钮
const isWindow = computed(() => props.mode === 'window')
// 侧栏视图形态：会话新建/切换由视图左栏承担（经 defineExpose 驱动），头部只留标题/积分/模型设置
const isView = computed(() => props.mode === 'view')

// ---- 状态 ----
const sessions = ref<ChatSession[]>([])
const activeSessionId = ref<number | null>(null)

// ---- 工作区（ADR 0018）：工作区是顶层实体，会话创建时固定归属；这里持有当前工作区与管理动作，
//      三种形态（抽屉 / 独立窗 / 侧栏视图）共用，侧栏经 expose 读取 ----
const workspaces = ref<Workspace[]>([])
/** 当前工作区 id：localStorage 共享（独立窗与主窗同 origin，切一处另一处同步） */
const WS_STORAGE_KEY = 'xhub.ai.activeWorkspaceId'
const activeWorkspaceId = ref<number | null>(null)
const currentWorkspace = computed<Workspace | null>(
  () => workspaces.value.find((w) => w.id === activeWorkspaceId.value) ?? null,
)
/** 当前工作区的普通会话：会话菜单 / 侧栏列表 / 空态都用它；其它工作区的会话与知识库专用会话不混显示 */
const visibleSessions = computed<ChatSession[]>(() =>
  sessions.value.filter((s) => s.workspace_id === activeWorkspaceId.value && s.kind !== 'kb'),
)

async function loadWorkspaces() {
  if (!isTauri()) return
  workspaces.value = await tauriApi.listWorkspaces()
  const saved = Number(localStorage.getItem(WS_STORAGE_KEY))
  const target =
    workspaces.value.find((w) => w.id === saved) ??
    workspaces.value.find((w) => w.is_default) ??
    workspaces.value[0]
  if (target && activeWorkspaceId.value !== target.id) activeWorkspaceId.value = target.id
}

/** 切工作区 = 换一组会话：当前会话不属于它就打开该工作区最近一条（没有则回到空白态）。
 *  进行中的回合不动——它按 turn_id 登记，与视图无关，切回来事件照常接上（Q20） */
function switchWorkspace(id: number) {
  if (id === activeWorkspaceId.value) return
  activeWorkspaceId.value = id
  localStorage.setItem(WS_STORAGE_KEY, String(id))
  const cur = sessions.value.find((s) => s.id === activeSessionId.value)
  if (cur && cur.workspace_id === id) return
  const first = visibleSessions.value[0]
  if (first) {
    void openSession(first.id)
  } else {
    activeSessionId.value = null
    messages.value = []
    pendingAttachments.value = []
    turnTasks.value = []
    liveTurnId.value = ''
    turnMeta.value = {}
    compactNote.value = null
    turnFlow.value = []
    streamingContent.value = ''
    streamingReasoning.value = ''
    reasoningView.value = ''
    streamHtml.value = ''
    streamError.value = ''
  }
}

/** 选目录 → 新建工作区 → 切到它（任意目录；目录名即工作区名，可事后重命名） */
async function createWorkspace() {
  if (!isTauri()) return
  try {
    const picked = await openDialog({ directory: true, multiple: false, title: '选择工作区目录' })
    const path = Array.isArray(picked) ? picked[0] : picked
    if (!path) return
    const ws = await tauriApi.createWorkspace({ path })
    await loadWorkspaces()
    switchWorkspace(ws.id)
    showToast(`已新建工作区「${ws.name}」`)
  } catch (err) {
    showToast(String(err))
  }
}

async function renameWorkspace(id: number, name: string) {
  try {
    await tauriApi.renameWorkspace(id, name)
    await loadWorkspaces()
  } catch (err) {
    showToast(String(err))
  }
}

async function deleteWorkspace(id: number) {
  try {
    await tauriApi.deleteWorkspace(id)
    showToast('工作区已删除，其会话已归入默认工作区（目录与文件未动）')
    await Promise.all([loadWorkspaces(), loadSessions()])
  } catch (err) {
    showToast(String(err))
  }
}

/** 重新定位：同一工作区换目录（名字与会话归属不变）；默认工作区目录被移走时也走这里 */
async function relocateWorkspace(id: number) {
  if (!isTauri()) return
  try {
    const picked = await openDialog({ directory: true, multiple: false, title: `重新定位工作区：${workspaces.value.find((w) => w.id === id)?.name ?? ''}` })
    const path = Array.isArray(picked) ? picked[0] : picked
    if (!path) return
    await tauriApi.relocateWorkspace(id, path)
    await loadWorkspaces()
  } catch (err) {
    showToast(String(err))
  }
}

async function openWorkspaceDir(id: number) {
  try {
    await tauriApi.openWorkspaceDir(id)
  } catch (err) {
    showToast(String(err))
  }
}

async function rebuildDefaultWorkspaceDir() {
  try {
    await tauriApi.rebuildDefaultWorkspaceDir()
    await loadWorkspaces()
    showToast('默认工作区目录已重建')
  } catch (err) {
    showToast(String(err))
  }
}
const messages = ref<ChatMessage[]>([])
const input = ref('')

/** 每个会话各自的进行中回合：新建/切换会话时不再继承上一个会话的「思考中」与停止键。
 *  turnId 为空串 = 回合已开始但还没收到 TurnStart。 */
interface TurnState {
  turnId: string
  stopping: boolean
}
const turnStates = ref<Record<number, TurnState>>({})
/** 用户已点停止的回合：迟到的流式/工具事件一律丢弃（后端仍按自己的收尾口径落库） */
const stoppedTurns = new Set<string>()
const sending = computed(
  () => activeSessionId.value != null && !!turnStates.value[activeSessionId.value],
)
const streamingContent = ref('')
/** 推理模型的思维链增量累积（与正文分通道）：首个正文 / 工具调用 / 收尾边界收进 turnFlow 的 reasoning 块 */
const streamingReasoning = ref('')
/** 思维链的节流视图（纯文本，不走 markdown）：与正文同一次 80ms 节流刷新 */
const reasoningView = ref('')
/** 工具结果「查看全文」弹层（bash 输出等长文本；ADR 0018 Q23）：全文留在 tool 消息里，不另落文件 */
const fullView = ref<{ title: string; text: string; image?: string } | null>(null)
// 流式渲染节流产物：每次增量不再全量重解析 markdown，按 ~80ms 节流刷新，
// 避免长回复 O(n²) 的 marked 重解析与整块 v-html 替换把主线程卡死、反压流式推送
const streamHtml = ref('')
const streamError = ref('')
const models = ref<ChatModelConfig[]>([])
// 平台模型清单后台对账（chat-models-changed）的监听注销句柄
let unlistenModelsChanged: UnlistenFn | null = null
const selectedModel = ref('')
// 会话级推理等级：'' = 默认（跟随模型配置）；'off' | 'low' | 'medium' | 'high' = 覆盖模型思考模式
const thinkingMode = ref('')
const bodyEl = ref<HTMLElement | null>(null)
const inputEl = ref<HTMLTextAreaElement | null>(null)
// 内容区不在底部时显示「跳到底部」按钮
const showJumpBtn = ref(false)
/** 是否跟随底部：用户上翻后为 false（新内容不抢滚动）；滚回底部附近 / 强制滚动后恢复 true。
 *  不能用「内容变高后的距离」判断（审批卡片 / 长工具结果一出现就 >80px，会被误判成用户上翻）。 */
let followBottom = true
// 新建 / 切换对话下拉菜单
const menuOpen = ref(false)
const menuPos = ref({ x: 0, y: 0, width: 0, openUp: false })
const addBtnRef = ref<HTMLButtonElement | null>(null)
const menuRef = ref<HTMLElement | null>(null)

// ---- Agent 时间线（#t46）：工具卡片 / 内联审批 / 中断 ----
/** 工具卡片：一个工具调用从发起（running/awaiting）到结束（ok/error/denied）的实时状态。
 *  turnId 记录该调用所属回合：审批答复失败时可精准中断那一回合（0.9.0 修复）。 */
interface ToolCard {
  callId: string
  name: string
  args: string
  /** 危险等级；'' = 历史还原卡无从得知（落库消息不带 level），显示中性灰点 */
  level: 'read' | 'write' | 'dangerous' | ''
  status: 'running' | 'awaiting' | 'ok' | 'error' | 'denied'
  turnId: string
  summary: string
  detail: string
}
/** 中间过程文本块：模型在发起工具调用前后的叙述（0.9.0 起保留），默认折叠省空间 */
interface TextStep {
  kind: 'text'
  key: string
  /** 已渲染的 Markdown HTML（收进块时渲染一次） */
  html: string
}
/** 思维链块（推理模型）：一轮模型调用的 reasoning 全文，纯文本展示、默认折叠（进行中展开） */
interface ReasoningStep {
  kind: 'reasoning'
  key: string
  text: string
}
/** 时间线流程项：思维链 / 叙述文本 / 工具卡片按发生顺序混排（0.9.0 起文本保留为可折叠块） */
type TurnItem = ({ kind: 'card'; key: string } & ToolCard) | TextStep | ReasoningStep
const turnFlow = ref<TurnItem[]>([])
let stepSeq = 0
/** 本回合任务清单（ADR 0018 §6）：task_* 工具变更时后端推全量快照，时间线顶部渲染进度块 */
const turnTasks = ref<ChatTask[]>([])
/** 压缩分隔卡片（2026-12-30）：长会话自动压缩把更早的 turn 摘要化后标出 AI 的记忆边界，点开看摘要。
 *  实时压缩发生在回合开工时 → 挂在该回合过程顶部；重开会话还原时没有 live 回合 → 置顶 */
const compactNote = ref<{ summary: string; turns: number; open: boolean; turnId?: string } | null>(null)

// ---- 回合展示（2026-12-31，对齐 DSH）：每个回合一块——状态行 / 可折叠执行过程 / 产物卡片 / 最终回复 ----
/** 本会话实时回合的 turn_id（进行中或刚完成、turnFlow 还在承载其过程）；'' = 无，全部回合按落库消息还原 */
const liveTurnId = ref('')
/** 实时回合的运行时元信息（TurnDone / 出错 / 停止时写入；重开会话后清空、改从消息时间差推算） */
const turnMeta = ref<Record<string, TurnMeta>>({})
/** 执行过程展开态（按回合 key）；未设置时默认：进行中展开、已结束折叠 */
const turnOpen = ref<Record<string, boolean>>({})
/** 中间叙述块展开态（按块 key） */
const stepOpen = ref<Record<string, boolean>>({})
/** 工具卡片详情展开态（按 callId；审批中的危险操作默认展开参数） */
const cardDetailOpen = ref<Record<string, boolean>>({})
/** 产物卡片文件列表展开态（超过预览条数时可展开全部） */
const filesOpen = ref<Record<string, boolean>>({})
/** 产物卡片默认只列前几个文件，其余收进「显示全部」 */
const FILE_PREVIEW = 5
/** 进行中回合的「已用时」每秒走字 */
const nowTick = ref(Date.now())
let tickTimer: number | undefined
function ensureTicker() {
  if (tickTimer !== undefined) return
  tickTimer = window.setInterval(() => (nowTick.value = Date.now()), 1000)
}
function stopTicker() {
  if (tickTimer !== undefined) {
    clearInterval(tickTimer)
    tickTimer = undefined
  }
}
// 有回合在跑才走字（当前会话视角）；卸载时 onBeforeUnmount 收尾
watch(sending, (on) => (on ? ensureTicker() : stopTicker()))

// ---- 附件（ADR 0018 §7）：图片（image_url 内联）+ 文本类；入口 = 附件按钮 / 拖入输入区 / 粘贴截图 ----
const pendingAttachments = ref<ChatAttachment[]>([])
const attaching = ref(false)
const inputWrapEl = ref<HTMLElement | null>(null)
let unlistenDragDrop: UnlistenFn | null = null

/** 解析消息上的附件 JSON（坏 JSON 当无附件）；按消息对象缓存，避免模板每次渲染重复 JSON.parse */
const attsCache = new WeakMap<ChatMessage, ChatAttachment[]>()
function attsOf(m: ChatMessage): ChatAttachment[] {
  const hit = attsCache.get(m)
  if (hit) return hit
  const raw = (m.attachments ?? '').trim()
  if (!raw) {
    attsCache.set(m, [])
    return []
  }
  try {
    const v = JSON.parse(raw)
    const res = Array.isArray(v) ? (v as ChatAttachment[]) : []
    attsCache.set(m, res)
    return res
  } catch {
    attsCache.set(m, [])
    return []
  }
}

function fmtSize(n: number): string {
  if (n >= 1024 * 1024) return `${(n / 1048576).toFixed(1)}MB`
  if (n >= 1024) return `${(n / 1024).toFixed(0)}KB`
  return `${n}B`
}

/** 按路径上传（附件按钮 / 拖入）：逐个上传，单个失败只 toast 不影响其它 */
async function addAttachmentPaths(paths: string[]) {
  const sid = activeSessionId.value
  if (!sid || !isTauri()) return
  attaching.value = true
  try {
    for (const p of paths.slice(0, 5)) {
      try {
        pendingAttachments.value.push(await tauriApi.uploadChatAttachment(sid, p))
      } catch (err) {
        showToast(String(err))
      }
    }
  } finally {
    attaching.value = false
  }
}

async function pickAttachments() {
  if (!isTauri() || !activeSessionId.value) return
  try {
    const picked = await openDialog({ multiple: true, title: '添加附件（图片或文本文件）' })
    const paths = Array.isArray(picked) ? picked : picked ? [picked] : []
    if (paths.length) await addAttachmentPaths(paths)
  } catch (err) {
    showToast(String(err))
  }
}

/** 粘贴截图：浏览器只给 blob 没有路径，转 base64 走字节上传 */
async function onPaste(e: ClipboardEvent) {
  const files = Array.from(e.clipboardData?.files ?? []).filter((f) => f.type.startsWith('image/'))
  const sid = activeSessionId.value
  if (!files.length || !sid || !isTauri()) return
  e.preventDefault()
  attaching.value = true
  try {
    for (const f of files.slice(0, 5)) {
      const ext = f.type.split('/')[1]?.replace('jpeg', 'jpg') ?? 'png'
      const data = await new Promise<string>((resolve, reject) => {
        const r = new FileReader()
        r.onload = () => resolve(String(r.result).split(',')[1] ?? '')
        r.onerror = () => reject(new Error('读取粘贴的图片失败'))
        r.readAsDataURL(f)
      })
      const stamp = new Date().toISOString().replace(/[-:T]/g, '').slice(0, 14)
      try {
        pendingAttachments.value.push(await tauriApi.uploadChatAttachmentBytes(sid, `截图_${stamp}.${ext}`, data))
      } catch (err) {
        showToast(String(err))
      }
    }
  } finally {
    attaching.value = false
  }
}

function removeAttachment(i: number) {
  pendingAttachments.value.splice(i, 1)
}

function findCard(callId: string): (ToolCard & { kind: 'card'; key: string }) | undefined {
  const it = turnFlow.value.find((i) => i.kind === 'card' && i.callId === callId)
  return it as (ToolCard & { kind: 'card'; key: string }) | undefined
}

/** 追加一张工具卡片（去重以支持历史还原与实时事件重叠） */
function pushCard(c: ToolCard) {
  if (findCard(c.callId)) return
  // 危险操作的确认卡默认展开参数：只显示工具名就让用户点「允许」等于盲批（0.9.0 审查修复）
  cardDetailOpen.value[c.callId] = c.status === 'awaiting' && c.level === 'dangerous'
  turnFlow.value.push({ kind: 'card', key: `card_${c.callId}`, ...c })
}

/** 压缩分隔卡片：一会话只保留一张——新一次压缩（滚动摘要）覆盖旧的，归属回合随 liveTurnId / anchor 走。
 *  发新消息时**不清**：上一回合折叠区里的那张要留着（anchor 按 compacted_before_msg_id 定位回去） */
function pushDivider(d: { summary: string; turns: number; turnId?: string }) {
  compactNote.value = { open: false, ...d }
}

/** 模型产出的参数 JSON 原文 → 展示用（能格式化就缩进，坏 JSON 原样返回） */
function prettyArgs(args: string): string {
  if (!args.trim()) return ''
  try {
    return JSON.stringify(JSON.parse(args), null, 2)
  } catch {
    return args
  }
}

/** 把累积的思维链收进 turnFlow 的 reasoning 块（首个正文增量 / 工具调用 / 收尾边界调用） */
function flushReasoningToStep() {
  const text = streamingReasoning.value.trim()
  streamingReasoning.value = ''
  reasoningView.value = ''
  if (text) {
    turnFlow.value.push({ kind: 'reasoning', key: `reasoning_${++stepSeq}`, text })
  }
}

/** 把当前流式缓冲里的叙述文本收进可折叠的中间过程块。
 *  在回合边界（工具调用/审批到达）与出错收尾时调用：文字保留可见但不占地方。 */
function flushStreamToStep() {
  // 思维链先于正文：一段叙述之前若还有没收的 reasoning，先收
  flushReasoningToStep()
  const text = streamingContent.value.trim()
  streamingContent.value = ''
  cancelStreamRender()
  streamHtml.value = ''
  if (text) {
    turnFlow.value.push({ kind: 'text', key: `step_${++stepSeq}`, html: renderMd(text) })
  }
}

/** 当前会话进行中回合的 turn_id（中断按钮用） */
const activeTurnId = computed(() => {
  const sid = activeSessionId.value
  return sid != null ? (turnStates.value[sid]?.turnId ?? '') : ''
})
/** 当前会话是否已点过停止、正在等后端终态事件 */
const stopping = computed(() => {
  const sid = activeSessionId.value
  return sid != null ? !!turnStates.value[sid]?.stopping : false
})

function beginTurn(sessionId: number) {
  turnStates.value = { ...turnStates.value, [sessionId]: { turnId: '', stopping: false } }
}
function setTurnId(sessionId: number, turnId: string) {
  const cur = turnStates.value[sessionId]
  if (!cur) return
  turnStates.value = { ...turnStates.value, [sessionId]: { ...cur, turnId } }
}
function markStopping(sessionId: number) {
  const cur = turnStates.value[sessionId]
  if (!cur) return
  turnStates.value = { ...turnStates.value, [sessionId]: { ...cur, stopping: true } }
}
function endTurn(sessionId: number) {
  if (!(sessionId in turnStates.value)) return
  const next = { ...turnStates.value }
  delete next[sessionId]
  turnStates.value = next
}

/** 回合收尾后从库里重载消息：本回合的 assistant(tool_calls) / tool 消息此时已落库，
 *  重载后下一回合开始（liveTurnId 切换）时分组才能从消息还原执行过程与产物卡片 */
async function reloadTurnMessages(sessionId: number, fallback: ChatMessage) {
  if (sessionId !== activeSessionId.value) return
  try {
    const msgs = await tauriApi.listChatMessages(sessionId)
    if (sessionId !== activeSessionId.value) return
    messages.value = msgs
    await hydrateKbSources()
  } catch {
    if (sessionId === activeSessionId.value) messages.value = [...messages.value, fallback]
  }
}
/** 权限档快捷切换（§5：像模型选择器一样随时切）。初始值 = 设置里的持久默认档（loadDefaultPerm） */
const permMode = ref<'readonly' | 'ask' | 'full'>('ask')
const permOptions = [
  { value: 'readonly', label: '仅可查看' },
  { value: 'ask', label: '每次都问' },
  { value: 'full', label: '完全权限' },
] as const
const permLabel = computed(() => permOptions.find((o) => o.value === permMode.value)?.label ?? '')

// ---- 平台积分（#t47）：头部剩余积分 + 429 积分不足分流 ----
/** 账号完整状态（含积分账本）；loadModels 时随登录态一并刷新 */
const account = ref<AccountStatus | null>(null)
/** 当前选中的是不是 x-hub 平台（入口名或 platform:* 条目 id） */
const onPlatformModel = computed(
  () => selectedModel.value === PLATFORM_ENTRY_NAME || selectedModel.value.startsWith('platform:'),
)
const creditRemaining = computed(() =>
  account.value?.loggedIn && !account.value.error && platformEnabled.value && onPlatformModel.value
    ? account.value.creditRemaining
    : null,
)
/** 平台 429 insufficient_credits 的稳定 token（chat.rs 生成，前端据此渲染分流卡片而非裸报错） */
const INSUFFICIENT_TOKEN = 'insufficient_credits'
const isInsufficientCredits = computed(() => streamError.value.includes(INSUFFICIENT_TOKEN))

function levelClass(l: string): string {
  return l === 'dangerous' ? 'lv-danger' : l === 'write' ? 'lv-write' : l === 'read' ? 'lv-read' : ''
}
function statusText(s: ToolCard['status']): string {
  return s === 'running' ? '执行中' : s === 'awaiting' ? '等待确认' : s === 'ok' ? '完成' : s === 'denied' ? '已拒绝' : '失败'
}
/** 审批三按钮（§5：允许 / 拒绝 / 本会话允许），回答后卡片回到执行中。
 * 0.9.0 修复：答复落空（确认已被处理/已失效，如回合已被停止）时把该卡标记失败
 * 并顺手中断其所属回合——后端等待审批的循环会立刻收尾，不再永久挂起。 */
async function respondApproval(card: ToolCard, answer: 'once' | 'always' | 'deny') {
  card.status = 'running'
  try {
    await tauriApi.respondAgentApproval(card.turnId ?? '', card.callId, answer)
  } catch (err) {
    card.status = 'error'
    showToast(String(err))
    if (card.turnId) {
      tauriApi.cancelAgentTurn(card.turnId).catch(() => {})
    }
  }
}
/** 中断当前回合：先本地立即冻结流式输出（不等后端），再通知后端掐断请求。
 *  已执行的操作不回滚；后端稍后的终态事件只用来清掉回合状态。 */
async function stopTurn() {
  const sid = activeSessionId.value
  const turnId = activeTurnId.value
  if (sid == null || !turnId) return
  stoppedTurns.add(turnId)
  markStopping(sid)
  // 冻结当前已流出的文字：丢弃节流中的渲染任务，但把已有缓冲完整渲染一次
  cancelStreamRender()
  streamHtml.value = streamingContent.value ? renderMd(streamingContent.value) : ''
  try {
    await tauriApi.cancelAgentTurn(turnId)
  } catch (err) {
    endTurn(sid)
    stoppedTurns.delete(turnId)
    showToast(String(err))
  }
}

/** 还原仍在等待确认的审批（0.9.0）：挂起审批不落库，面板重开/切回会话后原先
 *  只剩「停止」自救；现在向后端查询该会话的挂起审批，恢复可操作的 awaiting 卡片。
 *  若回合仍在跑，同时恢复 sending/activeTurnId，让流式与停止键接得上。 */
async function restorePendingApprovals(sessionId: number) {
  let pending: AgentApprovalAsk[] = []
  try {
    pending = await tauriApi.listAgentApprovals(sessionId)
  } catch {
    return
  }
  // 慢响应期间用户可能已切到别的会话：旧会话的挂起卡片不能混进新会话的时间线（0.9.0 审查修复）
  if (activeSessionId.value !== sessionId) return
  for (const p of pending) {
    pushCard({
      callId: p.callId,
      name: p.name,
      args: p.args,
      level: (p.level as ToolCard['level']) || 'write',
      status: 'awaiting',
      turnId: p.turnId,
      summary: '',
      detail: '',
    })
  }
  if (pending.length) {
    if (!turnStates.value[sessionId]) beginTurn(sessionId)
    if (!turnStates.value[sessionId]?.turnId) setTurnId(sessionId, pending[0].turnId)
    liveTurnId.value = pending[0].turnId
  }
}

const activeSession = computed(() => sessions.value.find((s) => s.id === activeSessionId.value) ?? null)
// 顶部直接显示当前对话标题（未命名时为「新对话」）
const currentTitle = computed(() => activeSession.value?.title || '新对话')

// ---- 知识库问答（会话级开关 + 范围；检索只发生在 AI 助手） ----
// 开关状态按会话持久化在 chat_sessions.kb_scope：null=关；有值=开+范围。
// 真正的工具门控在后端：关时工具清单里没有 kb_search，开启时 scope 由宿主注入。
const kbScope = ref<KbScope | null>(null)
const kbCollections = ref<KbCollection[]>([])
const kbDocuments = ref<KbDocument[]>([])
const kbVectorStatus = ref<KbVectorStatus | null>(null)
const kbResolved = ref<Record<number, KbResolvedChunk>>({})
const kbSourcesByMsg = ref<Record<number, KbResolvedChunk[]>>({})
let unlistenKb: UnlistenFn | null = null
let kbReloadTimer: number | undefined
let kbHydrateSeq = 0

function parseKbScope(raw?: string | null): KbScope | null {
  if (!raw) return null
  try {
    const s = JSON.parse(raw) as { kind?: string; id?: unknown; ids?: unknown }
    if (s?.kind === 'all') return { kind: 'all' }
    if ((s?.kind === 'collection' || s?.kind === 'document') && typeof s.id === 'number') {
      return { kind: s.kind, id: s.id }
    }
    if (s?.kind === 'documents' && Array.isArray(s.ids)) {
      const ids = s.ids.filter((x): x is number => typeof x === 'number' && x > 0)
      if (ids.length) return { kind: 'documents', ids }
    }
  } catch {
    // 坏值当作关闭（与后端 parse_scope 同口径）
  }
  return null
}

const kbOn = computed(() => kbScope.value !== null)
const kbScopeValue = computed(() => {
  const s = kbScope.value
  if (!s) return 'all'
  if (s.kind === 'collection') return `c:${s.id}`
  if (s.kind === 'document') return `d:${s.id}`
  if (s.kind === 'documents') return 'documents'
  return 'all'
})
const kbScopeOptions = computed(() => {
  const opts: { value: string; label: string; group: string }[] = [{ value: 'all', label: '全部资料', group: '' }]
  // 当前范围是知识库页筛选/搜索出的资料集合时，给下拉一个对应项（选中它 = 保持当前范围）
  const curScope = kbScope.value
  if (curScope?.kind === 'documents') {
    opts.push({ value: 'documents', label: `当前筛选（${curScope.ids.length} 份资料）`, group: '' })
  }
  for (const c of kbCollections.value) opts.push({ value: `c:${c.id}`, label: `集合：《${c.name}》`, group: '集合' })
  for (const d of kbDocuments.value) opts.push({ value: `d:${d.id}`, label: `文档：《${d.title}》`, group: '文档' })
  const cur = kbScope.value
  if (cur?.kind === 'collection' && !kbCollections.value.some((c) => c.id === cur.id)) {
    opts.push({ value: `c:${cur.id}`, label: `集合 #${cur.id}`, group: '集合' })
  }
  if (cur?.kind === 'document' && !kbDocuments.value.some((d) => d.id === cur.id)) {
    opts.push({ value: `d:${cur.id}`, label: `文档 #${cur.id}`, group: '文档' })
  }
  return opts
})
const kbScopeLabel = computed(() => {
  const s = kbScope.value
  if (!s) return ''
  if (s.kind === 'collection') return `集合《${kbCollections.value.find((c) => c.id === s.id)?.name ?? `#${s.id}`}》`
  if (s.kind === 'document') return `文档《${kbDocuments.value.find((d) => d.id === s.id)?.title ?? `#${s.id}`}》`
  if (s.kind === 'documents') return `当前筛选（${s.ids.length} 份资料）`
  return '全部资料'
})
const kbModeLabel = computed(() => (kbVectorStatus.value?.hybridAvailable ? '混合检索' : '关键词检索'))

async function loadKbMeta() {
  if (!isTauri()) return
  try {
    const [cs, docs, st] = await Promise.all([
      tauriApi.kbCollectionsList(),
      tauriApi.kbDocumentsList({ status: 'ready', limit: 200 }),
      tauriApi.kbVectorStatus(),
    ])
    kbCollections.value = cs
    kbDocuments.value = docs
    kbVectorStatus.value = st
  } catch {
    // 知识库元信息加载失败不影响普通对话
  }
}
function scheduleKbMeta() {
  // 没用知识库就不拉集合 / 文档 / 向量状态（首次开启知识库时由 watch(kbOn) 触发加载）
  if (!kbOn.value) return
  if (kbReloadTimer) window.clearTimeout(kbReloadTimer)
  kbReloadTimer = window.setTimeout(() => void loadKbMeta(), 400)
}
watch(kbOn, (v) => {
  if (v) void loadKbMeta()
})

async function setKbScope(scope: KbScope | null) {
  if (sending.value) return
  const sid = activeSessionId.value
  if (!sid) return
  const prev = kbScope.value
  kbScope.value = scope
  try {
    const s = await tauriApi.setChatSessionKbScope(sid, scope)
    const idx = sessions.value.findIndex((x) => x.id === s.id)
    if (idx >= 0) sessions.value = sessions.value.map((x) => (x.id === s.id ? s : x))
  } catch (e) {
    kbScope.value = prev
    showToast(`设置知识库范围失败：${String(e)}`)
  }
}
function toggleKb() {
  if (sending.value || !activeSessionId.value) return
  void setKbScope(kbScope.value ? null : { kind: 'all' })
}
function onKbScopeSelect(v: string) {
  if (sending.value) return
  // 「当前筛选」项只用于展示当前范围；选中它不改变范围
  if (v === 'documents') return
  let scope: KbScope = { kind: 'all' }
  if (v.startsWith('c:')) scope = { kind: 'collection', id: Number(v.slice(2)) }
  else if (v.startsWith('d:')) scope = { kind: 'document', id: Number(v.slice(2)) }
  void setKbScope(scope)
}

/** 知识库页「用 AI 助手提问 / 问这份资料」入口：用专用知识库会话（kind='kb'），
 *  不污染当前工作区会话的历史与上下文；当前会话已是同范围的知识库会话时复用之。 */
function sameKbScope(a: KbScope | null, b: KbScope): boolean {
  if (!a || a.kind !== b.kind) return false
  if (a.kind === 'all') return true
  if (a.kind === 'documents') {
    return b.kind === 'documents' && a.ids.length === b.ids.length && a.ids.every((id, i) => id === b.ids[i])
  }
  if (b.kind === 'documents') return false
  return a.id === b.id
}
async function startKbAsk(scope: KbScope) {
  if (!isTauri()) return
  const cur = activeSession.value
  if (cur && cur.kind === 'kb' && sameKbScope(parseKbScope(cur.kb_scope ?? null), scope)) {
    focusInput()
    return
  }
  const s = await tauriApi.createChatSession({
    modelName: selectedModel.value || undefined,
    workspaceId: activeWorkspaceId.value ?? undefined,
    kind: 'kb',
  })
  sessions.value.unshift(s)
  await openSession(s.id)
  await setKbScope(scope)
  focusInput()
}

// ---- 回答里的 [[kb:id|标题]] 引用：渲染成 chip；收集来源卡；点引用打开知识库对应片段 ----
async function hydrateKbSources() {
  const seq = ++kbHydrateSeq
  const perMsg: Record<number, number[]> = {}
  const need = new Set<number>()
  for (const m of messages.value) {
    if (m.role !== 'assistant' || m.tool_calls) continue
    const ids = extractKbCitationIds(m.content)
    if (!ids.length) continue
    perMsg[m.id] = ids
    for (const id of ids) if (!kbResolved.value[id]) need.add(id)
  }
  if (need.size) {
    try {
      const res = await tauriApi.kbResolveChunks([...need])
      if (seq !== kbHydrateSeq) return
      if (res.length) {
        const next = { ...kbResolved.value }
        for (const r of res) next[r.chunkId] = r
        kbResolved.value = next
      }
    } catch {
      // 解析引用失败不阻塞消息展示（chip 仍在，点击时再试）
    }
  }
  if (seq !== kbHydrateSeq) return
  const cards: Record<number, KbResolvedChunk[]> = {}
  for (const [mid, ids] of Object.entries(perMsg)) {
    const arr = ids.map((id) => kbResolved.value[id]).filter((x): x is KbResolvedChunk => !!x)
    if (arr.length) cards[Number(mid)] = arr
  }
  kbSourcesByMsg.value = cards
}

const kbSummariesByTurn = computed<Record<string, string[]>>(() => {
  const map: Record<string, string[]> = {}
  for (const m of messages.value) {
    if (m.role !== 'tool' || m.tool_name !== 'kb_search' || m.tool_status !== 'ok' || !m.turn_id) continue
    const firstLine = (m.content || '').split('\n')[0].trim()
    if (!firstLine) continue
    if (!map[m.turn_id]) map[m.turn_id] = []
    map[m.turn_id].push(firstLine)
  }
  return map
})
function kbSummariesFor(turnId?: string | null): string[] {
  return turnId ? kbSummariesByTurn.value[turnId] ?? [] : []
}
function openKbSource(src: KbResolvedChunk) {
  emit('open-kb-citation', { documentId: src.documentId, chunkId: src.chunkId })
}

// 平台额度在对话里是**一个入口**：模型下拉只显示「x-hub 平台」，不逐个列出平台的具体模型
// ——具体用哪个由后端在多个平台模型之间负载切换（见 src-tauri commands::pick_chat_model）。
// 自备供应商照旧：按供应商分组逐个列出，用户选哪个就是哪个。
//（入口名与条目判定的单一来源在 api/tauri.ts，与 AiProviders 共用）

// 平台入口的真实凭据是**账号登录态**：开关开了但没登录时同样发不出去，这里提前把状态查出来
// （挂载与每次唤起都会随 loadModels 重查），让绿点/发送提示在发送前就说清原因
const accountLoggedIn = ref(false)

const platformEnabled = computed(() => models.value.some((m) => isPlatformModel(m)))

const modelOptions = computed(() => {
  const opts: { value: string; label: string; group: string }[] = []
  if (platformEnabled.value) {
    // 不设分组名：平台只有一个入口项，再套一层同名组头就成了「x-hub 平台 / x-hub 平台」两行
    opts.push({ value: PLATFORM_ENTRY_NAME, label: PLATFORM_ENTRY_NAME, group: '' })
  }
  for (const m of models.value) {
    if (isPlatformModel(m)) continue
    // 向量 / 重排模型不进 AI 对话模型下拉
    if ((m.model_type || 'chat') !== 'chat') continue
    // value 用模型**条目 id**而不是模型名：两个供应商可以提供同名模型（两个中转站都有
    // gpt-4o），用名字做 value 下拉里两项会同时高亮、后端 pick_chat_model 也只能命中
    // 第一条（2026-12-16 修）。会话/全局记忆随之存 id；老数据存的模型名按名字兼容解析
    opts.push({ value: m.id, label: modelLabel(m), group: modelGroup(m) })
  }
  return opts
})
const hasModels = computed(() => modelOptions.value.length > 0)

/** 会话/配置里存的模型键 → 下拉 value（模型条目 id 或平台入口名）。
 *  老会话存的是模型名（含历史会话存的具体平台模型名），按名字找到条目后归一成 id；
 *  找不到（模型已删）返回空串，调用方回落默认项。 */
function modelKeyOf(stored: string): string {
  if (!stored) return ''
  if (stored === PLATFORM_ENTRY_NAME) return PLATFORM_ENTRY_NAME
  // 只认聊天模型：向量 / 重排模型条目不能成为对话模型（旧会话/旧默认值指向它们时按未命中回落）
  const chat = models.value.filter((x) => isPlatformModel(x) || (x.model_type || 'chat') === 'chat')
  const m = chat.find((x) => x.id === stored) ?? chat.find((x) => x.name === stored)
  if (!m) return ''
  return isPlatformModel(m) ? PLATFORM_ENTRY_NAME : m.id
}

/** 打开会话时的选中值：模型清单已就绪就归一成条目 id；清单还没到（挂载时与会话加载并行）
 *  先原样持有会话键，loadModels 归一时再转——不能在这里回落默认项，否则会悄悄换掉
 *  会话自己选的模型。 */
function sessionModelValue(stored: string): string {
  if (models.value.length === 0) return stored
  return modelKeyOf(stored) || defaultModelName()
}

// 默认选中项：默认模型是平台条目（或只有平台条目）时用平台入口
function defaultModelName(): string {
  const def = models.value.find(
    (m) => m.is_default && (isPlatformModel(m) || (m.model_type || 'chat') === 'chat'),
  )
  if (def) return isPlatformModel(def) ? PLATFORM_ENTRY_NAME : def.id
  return modelOptions.value[0]?.value ?? ''
}

// 当前选中项是否已具备可用凭据：平台入口的凭据是账号登录态（开关开且已登录才可用）
const selectedReady = computed(() => {
  if (selectedModel.value === PLATFORM_ENTRY_NAME) {
    return platformEnabled.value && accountLoggedIn.value
  }
  return !!models.value.find((m) => m.id === selectedModel.value)?.has_api_key
})

// 绿点不亮时的一句缘由（悬停可见），把「为什么发不了」说在发送之前
const readyHint = computed(() => {
  if (selectedReady.value) return '模型就绪'
  if (selectedModel.value === PLATFORM_ENTRY_NAME) {
    if (!platformEnabled.value) return '平台额度未开启（设置 → AI 助手）'
    return '平台额度需登录账号（设置 → 账号）'
  }
  return '当前模型未配置 API Key（设置 → AI 助手）'
})

// 去掉小数尾部的 ".0"（如 1.0 → 1）
function trimZero(s: string): string {
  return s.endsWith('.0') ? s.slice(0, -2) : s
}

// token 数量格式化：≥1000 用 k，舍入后跨过 1000k（如 999500~999999）自动晋升 M，
// 否则原值（统计行三项共用；速度项单独带 tok/s）
function fmtTokens(n: number): string {
  if (n < 1000) return String(n)
  const k = trimZero((n / 1000).toFixed(1))
  if (parseFloat(k) < 1000) return k + 'k'
  return trimZero((n / 1_000_000).toFixed(1)) + 'M'
}

// 缓存率 = 缓存读取 / 输入
const cacheRate = computed(() => {
  const s = activeSession.value
  const input = s?.tokens_input ?? 0
  const cache = s?.tokens_cache_read ?? 0
  if (!input) return 0
  return Math.round((cache / input) * 100)
})

// ---- 当前上下文比例（最近一次模型调用的输入 tokens / 模型上下文窗口）----
const ctxPop = ref(false)
const ctxBtnRef = ref<HTMLButtonElement | null>(null)
const ctxPopRef = ref<HTMLElement | null>(null)
/** 弹窗定位（fixed，视口坐标）：left + bottom（弹窗底边在按钮顶边上方 6px；水平方向弹窗中部对齐按钮） */
const ctxPos = ref({ x: 0, y: 0 })
function toggleCtxPop() {
  if (ctxPop.value) {
    ctxPop.value = false
    return
  }
  const b = ctxBtnRef.value?.getBoundingClientRect()
  if (!b) return
  const center = b.left + b.width / 2
  const place = (w: number) => {
    const x = Math.max(8, Math.min(center - w / 2, window.innerWidth - w - 8))
    ctxPos.value = { x, y: window.innerHeight - b.top + 6 }
  }
  // 先按估算宽度定位，渲染后按实际宽度精调 → 弹窗水平居中在按钮上方
  place(240)
  ctxPop.value = true
  void nextTick(() => {
    const el = ctxPopRef.value
    if (el) place(el.offsetWidth)
  })
}
/** 当前选中模型的上下文窗口（tokens；0 = 未在模型设置里填写 → 不显示比例） */
const ctxWindow = computed(() => {
  const key = selectedModel.value
  const m = models.value.find((x) => x.id === key) ?? models.value.find((x) => x.name === key)
  return m?.context_window_tokens ?? 0
})
/** 最近一次模型调用的输入 token 数（含缓存） */
const ctxUsed = computed(() => activeSession.value?.last_input_tokens ?? 0)
const ctxPct = computed(() => {
  if (ctxWindow.value <= 0 || ctxUsed.value <= 0) return 0
  return Math.min(100, Math.round((ctxUsed.value / ctxWindow.value) * 100))
})
/** 最近一次请求中工具占用的上下文（估算 tokens：工具定义 + 历史工具调用与结果） */
const ctxToolTokens = computed(() => activeSession.value?.last_tool_context_tokens ?? 0)
const ctxRingDash = computed(() => {
  const r = 4.5
  const c = 2 * Math.PI * r
  return `${((ctxPct.value / 100) * c).toFixed(2)} ${c.toFixed(2)}`
})

// TPS = 累计输出 token / 累计生成秒数
const tps = computed(() => {
  const s = activeSession.value
  const out = s?.tokens_output ?? 0
  const ms = s?.elapsed_ms ?? 0
  if (!ms || !out) return 0
  return out / (ms / 1000)
})

// 选中后界面只展示大模型名称，不再展示供应商
function modelLabel(m: ChatModelConfig): string {
  return (m.model ?? '').trim() || m.name
}

// 下拉弹出层按供应商分组展示：上面是供应商标题，下面是该供应商的大模型
function modelGroup(m: ChatModelConfig): string {
  return (m.provider_name ?? '').trim() || (m.base_url ?? '').trim() || '其他'
}

// ---- 会话 ----
async function loadSessions() {
  if (!isTauri()) return
  sessions.value = await tauriApi.listChatSessions()
  // 当前会话已不属于当前工作区（切了工作区 / 独立窗 refresh）：清掉，只从当前工作区里选
  const cur = sessions.value.find((s) => s.id === activeSessionId.value)
  if (cur && cur.workspace_id !== activeWorkspaceId.value) activeSessionId.value = null
  if (!activeSessionId.value) {
    const first = visibleSessions.value[0]
    if (first) await openSession(first.id)
  }
}

async function openSession(id: number) {
  activeSessionId.value = id
  streamingContent.value = ''
  streamingReasoning.value = ''
  reasoningView.value = ''
  streamError.value = ''
  // 待发附件 / 任务清单属于旧会话：切换即清，避免附件发到别的会话、任务串台
  pendingAttachments.value = []
  turnTasks.value = []
  // 切回仍在运行的会话：恢复其 live 回合（状态行才能显示「执行中」）
  liveTurnId.value = turnStates.value[id]?.turnId ?? ''
  turnMeta.value = {}
  turnOpen.value = {}
  stepOpen.value = {}
  cardDetailOpen.value = {}
  filesOpen.value = {}
  compactNote.value = null
  // 切换会话时清掉上一会话的渲染缓存，避免缓存随会话数量无限累积
  mdCache.clear()
  if (!isTauri()) return
  const [msgs, s] = await Promise.all([
    tauriApi.listChatMessages(id),
    tauriApi.listChatSessions().then((l) => l.find((x) => x.id === id) ?? null),
  ])
  // 过期响应守卫：连点两个会话时两次请求并发在途，后到的旧响应必须整单丢弃——
  // 否则会渲染旧会话的消息、恢复错会话的审批卡，还会把旧会话的模型名写进当前
  // 会话（commitSessionModel 按当前 activeSessionId 落库）
  if (activeSessionId.value !== id) return
  messages.value = msgs
  kbScope.value = parseKbScope(s?.kb_scope ?? null)
  thinkingMode.value = (s?.thinking_mode ?? '').trim()
  ctxPop.value = false
  void hydrateKbSources()
  // 新会话的时间线只挂挂起审批（历史回合的工具过程由分组 computed 从落库消息还原）。
  // activeTurnId 不清：切走的会话若回合仍在跑，回来后停止键要接得上
  turnFlow.value = []
  await restorePendingApprovals(id)
  if (s) {
    selectedModel.value = sessionModelValue(s.model_name)
    // 压缩过的会话：还原「更早的对话已压缩」分隔卡片（可展开看摘要）
    if (s.compacted_summary) compactNote.value = { summary: s.compacted_summary, turns: 0, open: false }
    // 同步本地会话条目（标题 / token 等可能已变化）
    const i = sessions.value.findIndex((x) => x.id === id)
    if (i >= 0) sessions.value = sessions.value.map((x) => (x.id === id ? s : x))
  }
  // 打开会话强制定位到最新消息（非 force 模式会因 scrollTop=0 误判「不在底部」而停在第一句）
  scrollToBottom(true)
  await commitSessionModel()
}

/// 把界面当前选中的模型写回当前会话。
///
/// **发送时后端只认会话里存的 model_name**（`send_chat_message` 按它解析模型配置，键 =
/// 平台入口名或模型条目 id），所以显示归一之后必须落库，否则会出现「界面显示 A、实际按 B 发」
/// 的错位：最典型的就是关掉平台额度后，老会话存的「x-hub 平台」已不可用，界面看着是别的模型、
/// 一发却报「平台额度未开启」。老会话存的模型名也在这里顺带写成条目 id。
async function commitSessionModel() {
  if (!isTauri() || !selectedModel.value) return
  const s = sessions.value.find((x) => x.id === activeSessionId.value)
  if (!s || s.model_name === selectedModel.value) return
  await tauriApi.setChatSessionModel(s.id, selectedModel.value)
  s.model_name = selectedModel.value
}

async function createSession() {
  if (!isTauri()) return
  // 新会话归当前工作区（ADR 0018：创建时固定归属）。
  // 当前是知识库问答会话时：新建知识库会话并继承当前范围（左上角标识为「知识库」）。
  const kbMode = kbOn.value
  const scope = kbScope.value
  const s = await tauriApi.createChatSession({
    modelName: selectedModel.value || undefined,
    workspaceId: activeWorkspaceId.value ?? undefined,
    kind: kbMode ? 'kb' : undefined,
  })
  sessions.value.unshift(s)
  await openSession(s.id)
  if (kbMode && scope) await setKbScope(scope)
}

async function deleteSession(id: number) {
  if (!isTauri()) return
  await tauriApi.deleteChatSession(id)
  // 后端会中断该会话的进行中回合；本地同步清掉回合状态，避免删完还残留「思考中」
  endTurn(id)
  sessions.value = sessions.value.filter((x) => x.id !== id)
  if (activeSessionId.value === id) {
    activeSessionId.value = null
    messages.value = []
    pendingAttachments.value = []
    turnTasks.value = []
    streamingContent.value = ''
    kbScope.value = null
    thinkingMode.value = ''
    streamingReasoning.value = ''
    reasoningView.value = ''
    const first = visibleSessions.value[0]
    if (first) await openSession(first.id)
  }
}

// ---- 新建 / 切换对话下拉菜单 ----
function toggleMenu() {
  if (!menuOpen.value) {
    menuOpen.value = true
    void nextTick().then(positionMenu)
  } else {
    menuOpen.value = false
  }
}

function positionMenu() {
  const trigger = addBtnRef.value
  const menu = menuRef.value
  if (!trigger || !menu) return
  const tr = trigger.getBoundingClientRect()
  const gap = 6
  const width = 140
  // 加号在右侧：菜单右对齐到加号，向左展开，避免超出屏幕右缘
  const x = Math.max(8, Math.min(tr.right - width, window.innerWidth - width - 8))
  const spaceBelow = window.innerHeight - tr.bottom - 8
  const spaceAbove = tr.top - 8
  const menuHeight = menu.offsetHeight
  let y: number
  let openUp = false
  if (spaceBelow >= menuHeight + gap) {
    y = tr.bottom + gap
  } else if (spaceAbove >= menuHeight + gap) {
    y = Math.max(8, tr.top - menuHeight - gap)
    openUp = true
  } else {
    y = Math.max(8, Math.min(tr.bottom + gap, window.innerHeight - menuHeight - 8))
  }
  menuPos.value = { x, y, width, openUp }
}

function onPickSession(id: number) {
  menuOpen.value = false
  void openSession(id)
}

async function onNewSession() {
  menuOpen.value = false
  await createSession()
}

function onWindowClick(e: MouseEvent) {
  if (ctxPop.value) ctxPop.value = false
  if (!menuOpen.value) return
  const t = e.target as HTMLElement
  if (addBtnRef.value?.contains(t) || menuRef.value?.contains(t)) return
  menuOpen.value = false
}

function onWindowKeydown(e: KeyboardEvent) {
  if (e.key === 'Escape' && fullView.value) {
    fullView.value = null
    return
  }
  if (e.key === 'Escape' && ctxPop.value) {
    ctxPop.value = false
    return
  }
  if (e.key === 'Escape' && menuOpen.value) menuOpen.value = false
}

function onWindowResize() {
  if (menuOpen.value) positionMenu()
}

// ---- 模型 ----
async function loadModels() {
  if (!isTauri()) return
  models.value = await tauriApi.getChatModels()
  // 平台入口的凭据是账号登录态，一并刷新（登录/退出只会发生在设置页，面板下次唤起时自然重查）
  // 完整状态留存（含积分账本），头部剩余积分用（#t47）
  account.value = await tauriApi.accountStatus()
  accountLoggedIn.value = account.value.loggedIn
  // 配置一次读取两用：权限默认档 + 全局记住的模型选择
  let cfg: AppConfig | null = null
  try {
    cfg = await tauriApi.getUiConfig()
  } catch {
    // 读不到配置就保持当前值，不影响对话
  }
  applyDefaultPerm(cfg)
  // 归一当前选中值：历史会话存的可能是某个具体平台模型名（平台已折叠成入口）或自备模型名
  // （统一转成条目 id），也可能是已被移除的自备模型 —— 前两者归一保留，后者回落到默认项
  const cur = modelKeyOf(selectedModel.value)
  if (cur && modelOptions.value.some((o) => o.value === cur)) {
    selectedModel.value = cur
  } else {
    // 没有会话挂着的实例从全局记忆恢复上次选择；会话实例由 openSession 按会话自己的
    // model_name 恢复，不掺入全局值。记忆值先经 modelKeyOf 归一（老配置存的是模型名），
    // 归一后也不在 options（模型被删/下架）时仍回落默认项
    const rememberedRaw = activeSessionId.value === null ? (cfg?.chat_selected_model ?? '') : ''
    const remembered = modelKeyOf(rememberedRaw)
    selectedModel.value =
      remembered && modelOptions.value.some((o) => o.value === remembered)
        ? remembered
        : defaultModelName()
  }
  await commitSessionModel()
}

/** 权限档快捷切换的初始值 = 设置里的持久默认档（#t47）。
 *  loadModels（模型配置保存 / 平台对账后经 chat-models-changed 触发）也会重走这里：
 *  设置改了默认档，面板即刻对齐 */
function applyDefaultPerm(cfg: AppConfig | null) {
  const mode = cfg?.agent_permission_mode
  if (mode === 'readonly' || mode === 'full') {
    permMode.value = mode
  } else {
    permMode.value = 'ask'
  }
}

/** 平台回合结束后刷新剩余积分（服务端按 usage 结算，本地不推算）；失败静默 */
function refreshCredits() {
  if (!isTauri() || !platformEnabled.value) return
  void tauriApi
    .accountStatus()
    .then((st) => {
      account.value = st
      accountLoggedIn.value = st.loggedIn
    })
    .catch(() => {})
}

async function switchModel(name: string) {
  selectedModel.value = name
  if (!isTauri()) return
  // 全局记住本次选择：重启/重开面板后，无会话态仍回到这里（写入失败静默，不影响对话）
  void tauriApi.setChatSelectedModel(name).catch(() => {})
  if (!activeSessionId.value) return
  await tauriApi.setChatSessionModel(activeSessionId.value, name)
  const s = sessions.value.find((x) => x.id === activeSessionId.value)
  if (s) s.model_name = name
}

function openModelSettings() {
  emit('open-model-settings')
}

/** 会话级推理等级：'' = 默认（跟随模型配置）；off / low / medium / high = 覆盖模型思考模式 */
async function setThinkingMode(v: string) {
  const sid = activeSessionId.value
  if (!sid) return
  try {
    const s = await tauriApi.setChatSessionThinkingMode(sid, v || null)
    const i = sessions.value.findIndex((x) => x.id === s.id)
    if (i >= 0) sessions.value = sessions.value.map((x) => (x.id === s.id ? s : x))
    thinkingMode.value = (s.thinking_mode ?? '').trim()
  } catch (e) {
    showToast(`设置推理等级失败：${String(e)}`)
  }
}

// ---- 发送 ----
async function send() {
  // 只有附件没有文字也允许发送（正文给一句占位）；文字与附件都没有才拦
  const attachments = pendingAttachments.value.slice()
  const content = input.value.trim() || (attachments.length ? '请查看附件' : '')
  if (!content || sending.value || !activeSessionId.value || !isTauri()) return
  if (!hasModels.value) {
    showToast('请先配置大模型（设置 → AI 助手）', {
      label: '去配置',
      onClick: openModelSettings,
    })
    return
  }
  if (!selectedReady.value) {
    // 未登录账号要走设置 → 账号，「去配置」跳的是 AI 助手分区，指错了路——这种情况不给按钮
    const needLogin =
      selectedModel.value === PLATFORM_ENTRY_NAME && platformEnabled.value && !accountLoggedIn.value
    showToast(readyHint.value, needLogin ? undefined : { label: '去配置', onClick: openModelSettings })
    return
  }

  // 回合所属会话：期间用户切到其它会话/新建会话时，消息视图的变更全部跳过
  //（回到本会话时 openSession 会从库里重拉），回合状态按会话各自记录。
  const turnSessionId = activeSessionId.value

  // 追加用户消息 + 创建流式回复占位
  const userMsg: ChatMessage = {
    id: Date.now(),
    session_id: turnSessionId,
    role: 'user',
    content,
    attachments: attachments.length ? JSON.stringify(attachments) : undefined,
    created_at: new Date().toISOString(),
  }
  messages.value.push(userMsg)
  input.value = ''
  pendingAttachments.value = []
  beginTurn(turnSessionId)
  // 上一次的实时回合状态到此为止：liveTurnId 由 TurnStart 重新标记
  liveTurnId.value = ''
  streamingContent.value = ''
  streamingReasoning.value = ''
  reasoningView.value = ''
  streamError.value = ''
  // 新回合：清上一回合的时间线（中间过程块 + 工具卡片）；压缩分隔卡保留——它属于上一回合的折叠区，
  // 由 compactAnchor 按会话的 compacted_before_msg_id 挂回去，本回合若再压缩则由 compacted 事件覆盖
  turnFlow.value = []
  turnTasks.value = []
  // 用户主动发送：强制定位到最新消息，后续流式输出保持跟随
  scrollToBottom(true)
  // 点「发送」按钮发出的回合焦点会落在按钮上，拉回输入框（Enter 发送时本来就在，多余但无害）
  focusInput()

  // 本回合的 turn_id：TurnStart/工具事件首次到达时补上；停止后用它过滤迟到增量
  let thisTurnId = ''

  try {
    const kbArg = kbScope.value ? { scope: kbScope.value } : null
    // 知识库问答固定只读档（后端同样强制）；关 = 与普通对话完全一样
    const sendPerm = kbArg ? 'readonly' : permMode.value
    await tauriApi.sendAgentMessage(turnSessionId, content, sendPerm, kbArg, (e: ChatStreamEvent) => {
      const cross = activeSessionId.value !== turnSessionId
      const stopped = !!thisTurnId && stoppedTurns.has(thisTurnId)
      if (e.type === 'chunk') {
        if (cross || stopped) return
        // 首个正文增量到达 = 这一轮「想完了」：把思维链收成块，正文开始流式
        if (!streamingContent.value && streamingReasoning.value) flushReasoningToStep()
        streamingContent.value += e.content
        scheduleStreamRender()
        scrollToBottom()
      } else if (e.type === 'reasoning') {
        if (cross || stopped) return
        streamingReasoning.value += e.content
        scheduleStreamRender()
        scrollToBottom()
      } else if (e.type === 'turnStart') {
        // 回合开工即拿到 turn_id：停止键立刻亮出（不等首个工具事件）
        thisTurnId = e.turnId
        // 回填刚发出的 user 消息的 turn_id（前端构造时还没有）：分组靠它把本回合认成 live、查到收尾状态。
        // 用户已切走时 messages 是别的会话、find 不到，自然不回填
        const um = messages.value.find((m) => m.id === userMsg.id)
        if (!cross) {
          liveTurnId.value = e.turnId
          if (um && !um.turn_id) um.turn_id = e.turnId
        }
        setTurnId(turnSessionId, e.turnId)
      } else if (e.type === 'compacted') {
        // 长会话压缩发生在开工时：时间线顶部标出记忆边界，用户知道 AI 从哪一轮开始「只记得摘要」
        thisTurnId = e.turnId
        setTurnId(turnSessionId, e.turnId)
        if (cross || stopped) return
        liveTurnId.value = e.turnId
        pushDivider({ summary: e.summary, turns: e.turns, turnId: e.turnId })
        scrollToBottom()
      } else if (e.type === 'tasks') {
        if (cross || stopped) return
        turnTasks.value = e.tasks
        scrollToBottom()
      } else if (e.type === 'toolCall') {
        thisTurnId = e.turnId
        setTurnId(turnSessionId, e.turnId)
        if (cross || stopped) return
        liveTurnId.value = e.turnId
        // 回合边界：把上一段叙述收进可折叠的中间过程块（0.9.0 起保留）
        flushStreamToStep()
        pushCard({
          callId: e.callId,
          name: e.name,
          args: e.args,
          level: (e.level as ToolCard['level']) || 'read',
          status: 'running',
          turnId: e.turnId,
          summary: '',
          detail: '',
        })
        // 等待确认：强制展开该回合过程区并滚到底部，保证确认卡片可见
        turnOpen.value[e.turnId] = true
        scrollToBottom(true)
      } else if (e.type === 'toolResult') {
        if (cross || stopped) return
        const card = findCard(e.callId)
        if (card) {
          card.status = e.ok ? 'ok' : 'error'
          card.summary = e.summary
          card.detail = e.detail
        }
        scrollToBottom()
      } else if (e.type === 'approvalRequest') {
        thisTurnId = e.turnId
        setTurnId(turnSessionId, e.turnId)
        if (cross || stopped) return
        liveTurnId.value = e.turnId
        flushStreamToStep()
        pushCard({
          callId: e.callId,
          name: e.name,
          args: e.args,
          level: (e.level as ToolCard['level']) || 'write',
          status: 'awaiting',
          turnId: e.turnId,
          summary: '',
          detail: '',
        })
        scrollToBottom()
      } else if (e.type === 'turnDone') {
        thisTurnId = e.turnId
        endTurn(turnSessionId)
        refreshCredits()
        if (!cross) {
          liveTurnId.value = e.turnId
          cancelStreamRender()
          streamHtml.value = ''
          // 中间过程与最终回复都以库里的权威消息为准：重载后本回合的 tool 消息一并带回，
          // 下一回合开始 liveTurnId 切换、本回合转为历史时过程与产物才不会消失
          void reloadTurnMessages(turnSessionId, e.message)
          // 流末尾补推的思维链尾巴先收进块（后端攒批的最后一段在流结束时才到）
          flushReasoningToStep()
          streamingContent.value = ''
          // 状态行数据源：后端计时（含压缩耗时）+ 按文件聚合的产物；过程回到默认折叠态
          settleTurn(e.turnId, 'done', e.elapsedMs, e.fileChanges)
        }
        const idx = sessions.value.findIndex((x) => x.id === e.session.id)
        if (idx >= 0) {
          sessions.value = sessions.value
            .map((x) => (x.id === e.session.id ? e.session : x))
            .sort((a, b) => b.updated_at.localeCompare(a.updated_at))
        } else {
          sessions.value.unshift(e.session)
        }
        if (!cross) scrollToBottom(true)
        // 回合结束：焦点回输入框，接着问下一句不用再点一下
        if (!cross) focusInput()
        stoppedTurns.delete(thisTurnId)
      } else if (e.type === 'done') {
        endTurn(turnSessionId)
        if (!cross) {
          cancelStreamRender()
          streamHtml.value = ''
          // 用后端落库的权威消息替换占位回复
          const i = messages.value.findIndex((m) => m.id === userMsg.id)
          messages.value = [...messages.value.slice(0, i + 1), e.message]
          flushReasoningToStep()
          streamingContent.value = ''
          if (e.message.turn_id) liveTurnId.value = e.message.turn_id
          settleTurn(e.message.turn_id ?? liveTurnId.value, 'done', Date.now() - Date.parse(userMsg.created_at))
        }
        // 后端返回的会话含自动生成的标题与累计 token，直接替换本地条目
        const idx = sessions.value.findIndex((x) => x.id === e.session.id)
        if (idx >= 0) {
          sessions.value = sessions.value
            .map((x) => (x.id === e.session.id ? e.session : x))
            .sort((a, b) => b.updated_at.localeCompare(a.updated_at))
        } else {
          sessions.value.unshift(e.session)
        }
        if (!cross) scrollToBottom(true)
        if (!cross) focusInput()
        stoppedTurns.delete(thisTurnId)
      } else if (e.type === 'error') {
        const wasStopped = stopped || (!!thisTurnId && stoppedTurns.has(thisTurnId))
        endTurn(turnSessionId)
        if (!cross) {
          // 思维链（含流末补推的尾巴）先进过程区；已流出的正文由下面的分支决定去向
          flushReasoningToStep()
          settleTurn(thisTurnId || liveTurnId.value, wasStopped ? 'stopped' : 'error', Date.now() - Date.parse(userMsg.created_at), e.fileChanges)
          cancelStreamRender()
          if (wasStopped) {
            // 用户主动停止：不渲染「出错了」，把已流出的正文保留成一条本地消息
            const partial = (e.partial || streamingContent.value).trim()
            if (partial) {
              messages.value = [
                ...messages.value,
                {
                  id: -Date.now(),
                  session_id: turnSessionId,
                  turn_id: thisTurnId || null,
                  role: 'assistant',
                  content: partial,
                  created_at: new Date().toISOString(),
                },
              ]
            }
            streamingContent.value = ''
            streamHtml.value = ''
          } else {
            streamError.value = e.message
            // 已流出的叙述收进中间过程块保留（可展开），不随气泡一起消失
            flushStreamToStep()
            if (e.partial) streamingContent.value = e.partial
            streamHtml.value = renderMd(streamingContent.value)
          }
          scrollToBottom(true)
          focusInput()
        }
        stoppedTurns.delete(thisTurnId)
      }
    }, attachments)
  } catch (err) {
    endTurn(turnSessionId)
    cancelStreamRender()
    streamError.value = String(err)
    if (liveTurnId.value) settleTurn(liveTurnId.value, 'error', Date.now() - Date.parse(userMsg.created_at))
    // 发送失败（如模型未开图片支持）：附件退回待发区，用户改模型或删附件后重发
    if (attachments.length && !pendingAttachments.value.length) pendingAttachments.value = attachments
    focusInput()
  }
}

function scrollToBottom(force = false) {
  void nextTick(() => {
    const el = bodyEl.value
    if (!el) return
    if (force) {
      el.scrollTop = el.scrollHeight
      showJumpBtn.value = false
      followBottom = true
    } else if (followBottom) {
      // 之前在底部附近（或跟随中）才自动跟随，避免用户上翻查看时被打断
      el.scrollTop = el.scrollHeight
      showJumpBtn.value = false
    }
  })
}

// 用户手动滚动：不在底部（且内容可滚动）时显示跳转按钮
function onBodyScroll() {
  const el = bodyEl.value
  if (!el) return
  const gap = el.scrollHeight - el.scrollTop - el.clientHeight
  followBottom = gap < 80
  showJumpBtn.value = gap > 40
}

// ---- Markdown 渲染（代码块深色框 + 语言标签 + 复制按钮）----
function escapeHtml(s: string): string {
  return s
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
}

const mdRenderer = new Renderer()
mdRenderer.code = ({ text, lang }) => {
  const language = (lang ?? '').trim() || 'text'
  return (
    `<div class="code-block">` +
    `<div class="code-block-head"><span class="code-lang">${escapeHtml(language)}</span>` +
    `<button class="code-copy" type="button" data-copy>复制</button></div>` +
    `<pre class="code-pre"><code class="code-code">${escapeHtml(text)}</code></pre>` +
    `</div>`
  )
}

// 大模型输出可能是 Markdown，用 marked 渲染为 HTML（含代码块/列表/引用等）。
// ⚠️ 必须过 DOMPurify：模型输出是**不可信内容**，marked 默认不过滤内联 HTML，
// 而主窗口没有 CSP —— 直接 v-html 时，回复里的 `<img onerror>` / `<svg onload>`
// 就能执行任意脚本并调用应用的本地命令（启动程序 / 写配置 / 开网址）。
// 用户消息走插值渲染，不经这里。
function renderMd(text: string): string {
  if (!text) return ''
  const html = marked.parse(text, { async: false, renderer: mdRenderer }) as string
  const clean = DOMPurify.sanitize(html)
  // 引用 token 必须在 DOMPurify **之后** 替换：button 与 data-kb-chunk 是我们自己生成的可信标签；
  // 标题仍逐个 HTML 转义，防止模型输出里夹带 <script>/属性注入（纯函数口径见 utils/kbCite.ts）。
  return replaceKbCitations(clean)
}

// assistant 消息的 Markdown 渲染缓存（按消息 id 惰性缓存）。
// 模板里若直接写 `v-html="renderMd(m.content)"`，每次组件 re-render 都会对**每条历史消息**
// 重新全量 marked.parse：流式期间 streamingContent 每个 chunk 都在变 → 每 ~40ms 触发一次
// 全组件 re-render → 历史消息越长、条数越多，parse 越重，主线程被反复阻塞，表现为
// 对话越用越慢、滚动/输入不跟手。缓存后每条消息只 parse 一次，后续命中缓存零开销。
const mdCache = new Map<number, string>()

function mdHtml(m: ChatMessage): string {
  if (m.role !== 'assistant') return ''
  let html = mdCache.get(m.id)
  if (html === undefined) {
    html = renderMd(m.content)
    mdCache.set(m.id, html)
  }
  return html
}

// ---- 消息复制钮：默认隐藏、悬停对应消息才浮现；点击复制原文，短暂变主题色对勾 ----
const copiedMsgId = ref<number | null>(null)
let copiedTimer: ReturnType<typeof setTimeout> | null = null

// ---- 收录为剪藏：单条消息 / 当前整个对话 → 速记内置「剪藏」文件夹 + 「剪藏」标签 ----
const clippedMsgId = ref<number | null>(null)
let clippedTimer: ReturnType<typeof setTimeout> | null = null
const clipSavingId = ref<number | null>(null)
const clipSavingConversation = ref(false)

/** 取消息正文首行做剪藏标题：剥掉 Markdown 装饰与代码块，避免标题里出现 ### / ** / 反引号 */
function clipTitleOf(content: string, role: string): string {
  const plain = content
    .replace(/```[\s\S]*?```/g, ' ')
    .replace(/!\[([^\]]*)\]\([^)]*\)/g, '$1')
    .replace(/\[([^\]]+)\]\([^)]*\)/g, '$1')
    .replace(/<[^>]+>/g, ' ')
    .replace(/^\s{0,3}(#{1,6}|>|[-*+]|\d+[.)])\s+/gm, '')
    .replace(/[`*_~]/g, '')
  const line = plain
    .split(/\r?\n/)
    .map((s) => s.trim())
    .find(Boolean)
  return (line || (role === 'assistant' ? 'AI 回复' : '对话摘录')).slice(0, 60)
}

/** 把当前对话里可见的问答按时间顺序拼成 Markdown，作为一份剪藏文档 */
function conversationClipMarkdown(): string {
  return messages.value
    .filter((m) => m.role !== 'tool' && !m.tool_calls && m.content.trim())
    .map((m) => `## ${m.role === 'user' ? '我' : 'AI'}\n\n${m.content.trim()}`)
    .join('\n\n---\n\n')
}

/** 写入速记：每次都重新解析内置文件夹/标签（轻量对话窗没有全局 store，直接走命令） */
async function saveToClip(title: string, content: string): Promise<boolean> {
  const text = content.trim()
  if (!text) return false
  if (!isTauri()) {
    showToast('仅桌面端支持收录为剪藏')
    return false
  }
  try {
    const [folders, tags] = await Promise.all([tauriApi.listNoteFolders(), tauriApi.listTags()])
    let folder =
      folders.find((f) => f.builtin && f.name === '剪藏') ??
      folders.find((f) => f.parent_id == null && f.name === '剪藏')
    if (!folder) folder = await tauriApi.createNoteFolder('剪藏', null)
    let tag = tags.find((t) => t.builtin && t.name === '剪藏') ?? tags.find((t) => t.name === '剪藏')
    if (!tag) tag = await tauriApi.createTag('剪藏')
    const note = await tauriApi.createNoteIn(title || 'AI 对话摘录', text, folder.id, '')
    await tauriApi.setNoteTags(note.id, [tag.id])
    await emitTauri('notes-changed')
    showToast(`已收录到剪藏：${note.title}`)
    return true
  } catch (e) {
    showToast(`收录失败：${String(e)}`)
    return false
  }
}

async function saveMessageClip(m: ChatMessage) {
  if (!m.content.trim() || clipSavingId.value === m.id) return
  clipSavingId.value = m.id
  try {
    const ok = await saveToClip(clipTitleOf(m.content, m.role), m.content)
    if (ok) {
      clippedMsgId.value = m.id
      if (clippedTimer) clearTimeout(clippedTimer)
      clippedTimer = setTimeout(() => {
        clippedMsgId.value = null
      }, 1500)
    }
  } finally {
    clipSavingId.value = null
  }
}

async function saveConversationClip() {
  if (clipSavingConversation.value) return
  const markdown = conversationClipMarkdown()
  if (!markdown) {
    showToast('当前对话没有可收录的内容')
    return
  }
  clipSavingConversation.value = true
  try {
    await saveToClip(currentTitle.value, markdown)
  } finally {
    clipSavingConversation.value = false
  }
}

async function copyMessage(m: ChatMessage) {
  const text = m.content
  if (!text) return
  let ok = false
  try {
    await navigator.clipboard.writeText(text)
    ok = true
  } catch {
    // 剪贴板 API 不可用时回退 execCommand（与 AiProviders 同款做法）
    const ta = document.createElement('textarea')
    ta.value = text
    ta.style.position = 'fixed'
    ta.style.opacity = '0'
    document.body.appendChild(ta)
    ta.select()
    try {
      ok = document.execCommand('copy')
    } catch {
      ok = false
    }
    document.body.removeChild(ta)
  }
  if (!ok) {
    showToast('复制失败')
    return
  }
  copiedMsgId.value = m.id
  if (copiedTimer) clearTimeout(copiedTimer)
  copiedTimer = setTimeout(() => {
    copiedMsgId.value = null
  }, 1200)
}

// ---- 回合展示（对齐 DSH）：分组 + 状态行 + 可折叠过程 + 产物卡片；分组口径在 utils/chatTurns.ts ----
/** 实时回合收尾：写入状态行数据（状态 / 用时 / 产物），过程回到默认折叠态 */
function settleTurn(turnId: string, status: TurnMeta['status'], elapsedMs: number, fileChanges: FileChange[] = []) {
  if (!turnId) return
  const prev = turnMeta.value[turnId]
  turnMeta.value = {
    ...turnMeta.value,
    [turnId]: { status, elapsedMs, fileChanges: fileChanges.length ? fileChanges : (prev?.fileChanges ?? []) },
  }
  delete turnOpen.value[turnId]
}

/** 过程项（叙述块 / 工具卡片）的统一形态：live 回合取 turnFlow 实时对象，历史回合从落库消息还原 */
type ProcessItem =
  | { kind: 'text'; key: string; html: string }
  | { kind: 'reasoning'; key: string; text: string }
  | ({ kind: 'card'; key: string } & ToolCard)

// 分组结构不依赖每秒 tick：只在消息 / 回合状态变化时重算（历史分支的 meta 解析与聚合不再每秒重跑）
const turnGroups = computed<TurnGroup[]>(() => {
  const now = Date.now()
  const groups = groupTurns(messages.value, liveTurnId.value, turnMeta.value, now)
  for (const g of groups) {
    // live 回合的过程在 turnFlow / turnTasks 里，分组函数看不到
    if (g.isLive && (turnFlow.value.length > 0 || turnTasks.value.length > 0)) g.hasProcess = true
  }
  // 刚发送、TurnStart 还没到（liveTurnId 为空）：最后一组先按 live 渲染，流式占位才有地方挂
  const last = groups[groups.length - 1]
  if (!liveTurnId.value && sending.value && last) {
    last.isLive = true
    last.status = 'running'
    const startedAt = last.user ? parseTimestamp(last.user.created_at) : 0
    last.elapsedMs = startedAt ? Math.max(0, now - startedAt) : 0
    last.finishedAt = 0
  }
  return groups
})

/** 渲染用：进行中回合的「已用时」每秒走字（只复制 running 组，不重跑分组 / JSON.parse） */
const displayTurnGroups = computed<TurnGroup[]>(() => {
  const now = nowTick.value
  return turnGroups.value.map((g) => {
    if (g.status !== 'running' || !g.user) return g
    const tid = g.turnId ?? liveTurnId.value
    if (tid && turnMeta.value[tid]) return g
    const startedAt = parseTimestamp(g.user.created_at)
    if (!startedAt) return g
    return { ...g, elapsedMs: Math.max(0, now - startedAt) }
  })
})

/** 压缩分隔卡归属的回合（重开会话 / 下一回合起）：压缩发生在某回合开工时，挂在「已覆盖边界之后
 *  第一条消息」所在的回合的过程区顶部；live 回合直接挂（见 holdsCompact）。找不到返回空串 */
const compactAnchor = computed(() => {
  if (!compactNote.value || liveTurnId.value) return ''
  const boundary = activeSession.value?.compacted_before_msg_id ?? 0
  const first = messages.value.find((m) => m.id > boundary)
  if (!first) return ''
  const key = first.turn_id || `msg_${first.id}`
  return turnGroups.value.some((g) => g.key === key) ? key : ''
})
/** 该回合的过程区是否承载压缩分隔卡（承载的回合即使没有工具过程也显示状态行与折叠区） */
function holdsCompact(g: TurnGroup): boolean {
  if (!compactNote.value) return false
  // 压缩发生的那一回合：按 turnId 精确归属，避免下一回合 TurnStart 后分隔卡漂走
  if (compactNote.value.turnId) return g.turnId === compactNote.value.turnId
  // 重开会话还原的摘要没有 turnId：挂在压缩边界之后第一条消息所在回合
  return g.isLive || g.key === compactAnchor.value
}

const processCache = new WeakMap<TurnGroup, ProcessItem[]>()
function processItems(g: TurnGroup): ProcessItem[] {
  if (g.isLive) return turnFlow.value
  const hit = processCache.get(g)
  if (hit) return hit
  // 历史回合：叙述块与工具卡片按消息顺序混排（assistant(tool_calls) → tool×N → …）
  const cards = restoreCards(g.tools)
  const items: { id: number; item: ProcessItem }[] = []
  for (const m of g.steps) {
    // 一轮助手消息 = [思维链] + [叙述]：思维链排在该轮叙述与工具卡片之前
    if (m.reasoning?.trim()) items.push({ id: m.id, item: { kind: 'reasoning', key: `reasoning_${m.id}`, text: m.reasoning } })
    items.push({ id: m.id, item: { kind: 'text', key: `step_${m.id}`, html: mdHtml(m) } })
  }
  g.tools.forEach((m, i) => {
    const c = cards[i]
    // 落库消息不带等级：中性灰点，不把历史里执行过的写/危险操作伪装成绿色只读级（0.9.0 审查口径）
    items.push({
      id: m.id,
      item: { kind: 'card', key: `card_${c.callId}`, callId: c.callId, name: c.name, args: '', level: '', status: c.status, turnId: g.turnId ?? '', summary: c.summary, detail: c.detail },
    })
  })
  const res = items.sort((a, b) => a.id - b.id).map((x) => x.item)
  processCache.set(g, res)
  return res
}

/** 执行过程展开态：进行中默认展开（看得见进度），结束默认折叠成一行状态；用户点过的以点过的为准 */
function isTurnOpen(g: TurnGroup): boolean {
  return turnOpen.value[g.key] ?? g.status === 'running'
}
function toggleTurn(g: TurnGroup) {
  turnOpen.value[g.key] = !isTurnOpen(g)
}
function isCardOpen(callId: string): boolean {
  return !!cardDetailOpen.value[callId]
}
/** 中间叙述块展开态：回合进行中默认展开（看得到它边想边做），结束后随过程区一起折叠；用户点过的以点过的为准 */
function isStepOpen(g: TurnGroup, key: string): boolean {
  return stepOpen.value[key] ?? g.status === 'running'
}
function toggleCard(callId: string) {
  cardDetailOpen.value[callId] = !cardDetailOpen.value[callId]
}
/** live 回合有执行中 / 待确认的工具时，不显示「思考中」占位（卡片自带状态） */
const hasActiveCards = computed(() =>
  turnFlow.value.some((i) => i.kind === 'card' && (i.status === 'running' || i.status === 'awaiting')),
)
function visibleFiles(g: TurnGroup): FileChange[] {
  return filesOpen.value[g.key] ? g.fileChanges : g.fileChanges.slice(0, FILE_PREVIEW)
}
/** 产物卡片图标的组件映射（按改动类型） */
const FILE_ICONS: Record<FileChange['kind'], typeof FilePlus> = {
  created: FilePlus,
  modified: FilePen,
  deleted: FileX,
  moved: FileOutput,
}
/** 产物卡片点击：用系统默认程序打开（后端限定在工作区内）；已删除的文件不再存在，错误如实提示。
 *  被查看白名单拦下（可执行 / 脚本 / 含宏文档等）时给「打开所在文件夹」出口，由用户自行决定。 */
async function openChangedFile(fc: FileChange) {
  const ws = activeSession.value?.workspace_id
  if (ws == null || !isTauri()) return
  try {
    await tauriApi.openWorkspaceFile(ws, fc.abs)
  } catch (err) {
    showToast(String(err), {
      label: '打开所在文件夹',
      onClick: () => {
        void tauriApi.revealWorkspaceFile(ws, fc.abs).catch((e) => showToast(String(e)))
      },
    })
  }
}

// ---- 流式渲染节流 ----
// 首个 chunk 立即渲染（保住首字延迟手感），后续 ~80ms 内合并多次增量只重渲染一次
let lastRenderAt = 0
let renderTimer: number | undefined
function scheduleStreamRender() {
  if (renderTimer) return
  const now = performance.now()
  const delay = lastRenderAt === 0 ? 0 : Math.max(0, 80 - (now - lastRenderAt))
  renderTimer = window.setTimeout(() => {
    renderTimer = undefined
    lastRenderAt = performance.now()
    streamHtml.value = renderMd(streamingContent.value)
    reasoningView.value = streamingReasoning.value
    scrollToBottom()
  }, delay)
}
// 结束/出错时清掉挂起的节流定时器，避免卸载后写入
function cancelStreamRender() {
  if (renderTimer) {
    window.clearTimeout(renderTimer)
    renderTimer = undefined
  }
}

async function copyText(text: string): Promise<boolean> {
  try {
    if (navigator.clipboard) {
      await navigator.clipboard.writeText(text)
      return true
    }
  } catch {
    /* 降级到 execCommand */
  }
  try {
    const ta = document.createElement('textarea')
    ta.value = text
    ta.style.position = 'fixed'
    ta.style.opacity = '0'
    document.body.appendChild(ta)
    ta.select()
    const ok = document.execCommand('copy')
    document.body.removeChild(ta)
    return ok
  } catch {
    return false
  }
}

// 代码块复制按钮：v-html 内容走事件委托
async function onBodyClick(e: MouseEvent) {
  const target = e.target as HTMLElement | null
  // 知识库引用 chip：解析 chunk → 文档并让宿主切到知识库文档详情高亮
  const cite = target?.closest?.('.kb-cite') as HTMLElement | null
  if (cite) {
    const id = Number(cite.dataset.kbChunk)
    if (!Number.isFinite(id) || id <= 0) return
    let src = kbResolved.value[id]
    if (!src) {
      try {
        const list = await tauriApi.kbResolveChunks([id])
        if (list[0]) {
          src = list[0]
          kbResolved.value = { ...kbResolved.value, [id]: src }
        }
      } catch {
        showToast('定位引用失败：找不到对应片段')
        return
      }
    }
    if (!src) {
      showToast('这条引用对应的片段已不在知识库里')
      return
    }
    emit('open-kb-citation', { documentId: src.documentId, chunkId: id })
    return
  }
  const btn = target?.closest?.('.code-copy') as HTMLElement | null
  if (!btn) return
  const block = btn.closest('.code-block')
  const code = block?.querySelector('.code-code') as HTMLElement | null
  if (!code) return
  const ok = await copyText(code.textContent ?? '')
  if (ok) {
    btn.textContent = '已复制'
    btn.classList.add('copied')
    window.setTimeout(() => {
      btn.textContent = '复制'
      btn.classList.remove('copied')
    }, 1500)
  }
}

// ---- 面板尺寸拖拽 ----
// 左右方位调整宽度，上下方位调整高度；拖拽后同步父级（index.vue 用 chatDockStyle 定位）并持久化
let dragging = false
let startX = 0
let startY = 0
let startSize = 420

const isVertical = computed(() => props.side === 'top' || props.side === 'bottom')

const panelWidth = ref(450)
const panelHeight = ref(380)

function clampSize(v: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, v))
}

function onResizeDown(e: MouseEvent) {
  dragging = true
  startX = e.clientX
  startY = e.clientY
  startSize = isVertical.value ? panelHeight.value : panelWidth.value
  document.addEventListener('mousemove', onResizeMove)
  document.addEventListener('mouseup', onResizeUp)
  e.preventDefault()
}
function onResizeMove(e: MouseEvent) {
  if (!dragging) return
  if (isVertical.value) {
    let h: number
    const dy = e.clientY - startY
    // 顶部：向下拖变高；底部：向上拖变高
    h = props.side === 'top' ? startSize + dy : startSize - dy
    panelHeight.value = clampSize(h, 200, 640)
  } else {
    let w: number
    const dx = e.clientX - startX
    // 右侧：向左拖变宽；左侧：向右拖变宽
    w = props.side === 'right' ? startSize - dx : startSize + dx
    panelWidth.value = clampSize(w, 320, 640)
  }
  // 实时通知父级刷新停靠区尺寸，保证拖拽过程即时反馈
  emit('resized', panelWidth.value, panelHeight.value)
}
function onResizeUp() {
  dragging = false
  document.removeEventListener('mousemove', onResizeMove)
  document.removeEventListener('mouseup', onResizeUp)
  emit('resized', panelWidth.value, panelHeight.value)
  // 独立窗口形态的尺寸由窗口自身管理，不写回抽屉尺寸配置
  if (isTauri() && !isWindow.value) void tauriApi.setChatPanel(panelWidth.value, panelHeight.value, true)
}

let panelUnmounted = false
onMounted(async () => {
  window.addEventListener('click', onWindowClick)
  window.addEventListener('keydown', onWindowKeydown)
  window.addEventListener('resize', onWindowResize)
  if (!isTauri()) return
  if (!isWindow.value) {
    const [w, h] = await tauriApi.getChatPanel()
    panelWidth.value = w
    panelHeight.value = h
    emit('resized', w, h)
  }
  // 工作区先于会话：visibleSessions 依赖当前工作区，首开默认会话才不会挑到别的工作区
  await loadWorkspaces()
  await Promise.all([loadSessions(), loadModels()])
  // 知识库元信息延迟到首次开启知识库时再拉（watch(kbOn)）；当前会话已是知识库会话时立刻补拉
  if (kbOn.value) void loadKbMeta()
  // 模型配置落盘后刷新，两个触发源（约定 33）：① 平台模型清单后台对账（服务端加减模型）；
  // ② 设置页保存供应商 / 切换平台额度开关（`save_chat_models`，2026-12-15 修「增删改供应商后
  // 下拉仍是历史数据」——此前只有 ① 广播，本组件的 models 是私有快照、不读 store）。
  // 已打开的对话面板不必重开就能拿到新清单，loadModels 会顺带归一当前选中值
  // （被删的模型回落默认项并写回会话）
  const unModels = await listen('chat-models-changed', () => {
    void loadModels()
  })
  // 知识库资料 / 向量状态变了：刷新本会话范围选择器的集合与文档清单、模式小标
  unlistenKb = await listen('kb-changed', () => scheduleKbMeta())
  if (panelUnmounted) unModels()
  else unlistenModelsChanged = unModels
  // 文件拖到输入区（Tauri 原生拖放拦截了 HTML5 drop）：按落点是否在输入区矩形内判定（物理像素 → 逻辑）
  const unDrag = await listen<{ paths: string[]; position: { x: number; y: number } }>('tauri://drag-drop', (e) => {
    const el = inputWrapEl.value
    const paths = e.payload.paths ?? []
    if (!el || !paths.length) return
    const r = el.getBoundingClientRect()
    const s = window.devicePixelRatio || 1
    const x = e.payload.position.x / s
    const y = e.payload.position.y / s
    if (x >= r.left && x <= r.right && y >= r.top && y <= r.bottom) void addAttachmentPaths(paths)
  })
  if (panelUnmounted) unDrag()
  else unlistenDragDrop = unDrag
  if (isWindow.value) focusInput()
})

onBeforeUnmount(() => {
  panelUnmounted = true
  cancelStreamRender()
  stopTicker()
  if (copiedTimer) clearTimeout(copiedTimer)
  if (clippedTimer) clearTimeout(clippedTimer)
  if (kbReloadTimer) window.clearTimeout(kbReloadTimer)
  unlistenModelsChanged?.()
  unlistenKb?.()
  unlistenDragDrop?.()
  window.removeEventListener('click', onWindowClick)
  window.removeEventListener('keydown', onWindowKeydown)
  window.removeEventListener('resize', onWindowResize)
})

// 输入框自动增高（最多 6 行）
function autosize() {
  const el = inputEl.value
  if (!el) return
  el.style.height = 'auto'
  el.style.height = Math.min(el.scrollHeight, 132) + 'px'
}

/** 聚焦输入框：独立窗口每次唤起、每次发送、每个回合结束（含出错/停止）都调一次，
 *  用户接着问下一句不用再点一下。回复期间输入框不再 disabled（2026-12-30），所以发送中也能聚焦、
  *  能提前编辑下一句——Enter 在发送中由 send() 的 sending 守卫拦下，不会重复发送 */
function focusInput() {
  void nextTick(() => inputEl.value?.focus())
}

/** 会话重命名（侧栏「AI 助手」视图左栏经 expose 调用；抽屉菜单暂无此入口） */
async function renameSession(id: number, title: string) {
  if (!isTauri()) return
  const trimmed = title.trim()
  if (!trimmed) return
  const s = await tauriApi.renameChatSession(id, trimmed)
  sessions.value = sessions.value.map((x) => (x.id === id ? s : x))
}

defineExpose({
  /** 独立窗口唤起时重新拉会话与模型（期间主窗可能新建会话/改动模型配置）；
   * 隐藏期间 unload() 卸过消息的话，这里把当前会话的消息拉回来 */
  refresh: () => {
    void (async () => {
      // 主窗可能新建了工作区 / 切了当前工作区（localStorage 共享），唤起时一并重拉
      await loadWorkspaces()
      await Promise.all([loadSessions(), loadModels()])
      if (activeSessionId.value) await openSession(activeSessionId.value)
    })()
  },
  /** 独立窗口隐藏时卸载会话活堆（内存优化）：Low 只吐缓存吐不掉活堆，而消息
   * DOM + markdown 渲染缓存正是随聊天增长的活数据（隐藏后仍占几十 MB）。
   * 会话与消息都在 SQLite，唤起时 refresh() 重拉只要几十毫秒。
   * 流式进行中跳过——等这轮结束后下次隐藏再卸。 */
  unload: () => {
    if (sending.value) return
    messages.value = []
    liveTurnId.value = ''
    turnMeta.value = {}
    compactNote.value = null
    streamingContent.value = ''
    streamingReasoning.value = ''
    reasoningView.value = ''
    streamHtml.value = ''
    streamError.value = ''
    turnFlow.value = []
    mdCache.clear()
    kbSourcesByMsg.value = {}
    kbResolved.value = {}
  },
  focusInput,
  /** 从知识库页发起问答：打开本会话的知识库开关并设范围，聚焦输入框 */
  startKbAsk,
  // ---- 知识库问答（view 形态左栏的「知识库」标识与范围下拉经此驱动）----
  kbOn,
  kbScopeOptions,
  kbScopeValue,
  kbScopeLabel,
  onKbScopeSelect,
  // ---- 工作区（ADR 0018）：侧栏左栏的选择器与列表经此驱动 ----
  workspaces,
  activeWorkspaceId,
  visibleSessions,
  switchWorkspace,
  createWorkspace,
  renameWorkspace,
  deleteWorkspace,
  relocateWorkspace,
  openWorkspaceDir,
  rebuildDefaultWorkspaceDir,
  // ---- 侧栏「AI 助手」视图（mode=view）左栏会话列表的驱动接口 ----
  sessions,
  activeSessionId,
  openSession,
  createSession,
  deleteSession,
  renameSession,
})
</script>

<template>
  <div class="chat-panel" :class="['side-' + (props.side || 'right'), { 'mode-window': isWindow, 'mode-view': isView }]">
    <div v-if="!isWindow && !isView" class="resize-h" @mousedown="onResizeDown"></div>

    <div class="cp-header">
      <!-- 工作区切换器（ADR 0018）：抽屉 / 独立窗形态放头部；侧栏视图形态在左栏顶部另有一个。
           知识库问答会话时显示「知识库」标识（非独立工作区）：下拉切换知识库范围 -->
      <template v-if="!isView">
        <KbScopeSwitcher
          v-if="kbOn"
          :options="kbScopeOptions"
          :model-value="kbScopeValue"
          :scope-label="kbScopeLabel"
          @update:model-value="onKbScopeSelect"
        />
        <WorkspaceSwitcher
          v-else
          :workspaces="workspaces"
          :model-value="activeWorkspaceId"
          @update:model-value="switchWorkspace"
          @create="createWorkspace"
          @open-dir="openWorkspaceDir"
          @rename="renameWorkspace"
          @relocate="relocateWorkspace"
          @delete="deleteWorkspace"
          @rebuild-default="rebuildDefaultWorkspaceDir"
        />
      </template>
      <div class="cp-title" :title="currentWorkspace ? `${currentTitle}\n工作区：${currentWorkspace.path}` : currentTitle">{{ currentTitle }}</div>
      <!-- 平台剩余积分（#t47）：只在用平台入口时显示；点按去账号页兑换。
           每回合结束 refreshCredits 随结算刷新，本地不做推算 -->
      <button
        v-if="creditRemaining !== null"
        class="cp-credits"
        :class="{ low: creditRemaining <= 0 }"
        :title="creditRemaining > 0 ? '平台剩余积分（按 token 折算）' : '积分已用完，点击去兑换'"
        @click="emit('open-account-settings')"
      >
        <Zap :size="11" />
        剩余 {{ creditRemaining }} 积分
      </button>
      <div class="cp-spacer"></div>
      <button
        v-if="messages.length"
        class="cp-hbtn"
        type="button"
        title="把当前对话收录为剪藏文档"
        aria-label="把当前对话收录为剪藏文档"
        :disabled="clipSavingConversation"
        @click="saveConversationClip"
      >
        <BookmarkPlus :size="15" />
      </button>
      <!-- 视图形态：新建/切换会话在左栏列表，这里不再放第二个入口 -->
      <button
        v-if="!isView"
        ref="addBtnRef"
        class="cp-hbtn cp-add"
        :class="{ open: menuOpen }"
        title="新建 / 切换对话"
        aria-label="新建或切换对话"
        :aria-expanded="menuOpen"
        aria-haspopup="menu"
        @click="toggleMenu"
      >
        <Plus :size="16" />
      </button>
      <button class="cp-hbtn" title="模型设置" @click="openModelSettings">
        <Settings2 :size="15" />
      </button>
      <!-- 独立窗口形态：关闭由外层自制标题栏承担，这里不再放第二个关闭钮 -->
      <button v-if="!isWindow && !isView" class="cp-hbtn" title="收起面板" @click="emit('toggle')">
        <PanelRightClose :size="15" />
      </button>
    </div>

    <div class="cp-body-wrap">
      <div class="cp-body" ref="bodyEl" @scroll="onBodyScroll" @click="onBodyClick">
        <div v-if="visibleSessions.length === 0" class="cp-empty">
          <MessageSquare :size="26" :stroke-width="1.5" />
          <template v-if="hasModels">
            <p>还没有对话</p>
            <button class="cp-empty-btn" @click="createSession">开始新对话</button>
          </template>
          <template v-else>
            <p>还没有配置大模型</p>
            <p class="cp-empty-sub">先添加一个 OpenAI 兼容的模型端点，才能开始对话</p>
            <button class="cp-empty-btn" @click="openModelSettings">去配置大模型</button>
          </template>
        </div>

        <template v-else>
          <!-- 按回合渲染（对齐 DSH）：用户消息 → 状态行 → 可折叠执行过程 → 产物卡片 → 最终回复 -->
          <template v-for="g in displayTurnGroups" :key="g.key">
            <div v-if="g.user" class="msg user">
              <div class="ava">你</div>
              <div class="bubble-col">
                <div class="bubble">
                  <div v-if="attsOf(g.user).length" class="bubble-atts">
                    <template v-for="(a, ai) in attsOf(g.user)" :key="ai">
                      <img
                        v-if="a.kind === 'image'"
                        class="bubble-att-img"
                        :src="convertFileSrc(a.path)"
                        :alt="a.name"
                        :title="`${a.name}（点击查看）`"
                        draggable="false"
                        @click="fullView = { title: a.name, text: '', image: convertFileSrc(a.path) }"
                      />
                      <span v-else class="bubble-att-file" :title="a.path">
                        <FileText :size="12" aria-hidden="true" /> {{ a.name }} <i>{{ fmtSize(a.size) }}</i>
                      </span>
                    </template>
                  </div>
                  <span v-if="g.user.content && g.user.content !== '请查看附件'">{{ g.user.content }}</span>
                </div>
                <div class="msg-actions">
                  <button
                    class="msg-copy"
                    :class="{ copied: clippedMsgId === g.user.id }"
                    type="button"
                    :title="clippedMsgId === g.user.id ? '已收录到剪藏' : '收录为剪藏文档'"
                    :aria-label="clippedMsgId === g.user.id ? '已收录到剪藏' : '把这条消息收录为剪藏文档'"
                    :disabled="clipSavingId === g.user.id"
                    @click="saveMessageClip(g.user)"
                  >
                    <Check v-if="clippedMsgId === g.user.id" :size="12" :stroke-width="2.6" />
                    <BookmarkPlus v-else :size="12" :stroke-width="2" />
                  </button>
                  <button
                    class="msg-copy"
                    :class="{ copied: copiedMsgId === g.user.id }"
                    type="button"
                    :title="copiedMsgId === g.user.id ? '已复制' : '复制内容'"
                    :aria-label="copiedMsgId === g.user.id ? '已复制' : '复制这条消息内容'"
                    @click="copyMessage(g.user)"
                  >
                    <Check v-if="copiedMsgId === g.user.id" :size="12" :stroke-width="2.6" />
                    <Copy v-else :size="12" :stroke-width="2" />
                  </button>
                </div>
              </div>
            </div>

            <!-- AI 侧：状态行 / 过程 / 产物 / 回复共用一列（一个头像）；没有过程也没有回复的空组不渲染 -->
            <div v-if="g.hasProcess || g.reply || (g.isLive && sending)" class="msg ai turn-group" :class="g.status">
              <div class="ava">X</div>
              <div class="turn-col">
                <!-- 状态行：点按展开 / 收起该回合的全部执行过程 -->
                <button
                  v-if="g.hasProcess || holdsCompact(g)"
                  class="turn-status"
                  type="button"
                  :aria-expanded="isTurnOpen(g)"
                  @click="toggleTurn(g)"
                >
                  <ChevronDown :size="12" class="step-chev" :class="{ open: isTurnOpen(g) }" />
                  <span class="ts-text">{{ turnStatusText(g) }}</span>
                  <span v-if="g.status === 'running'" class="ts-pulse"></span>
                </button>

                <!-- 执行过程：压缩分隔（若有）+ 任务进度 + 叙述块 + 工具卡片按发生顺序 -->
                <div v-if="(g.hasProcess || holdsCompact(g)) && isTurnOpen(g)" class="turn-process">
                  <!-- 压缩分隔：压缩发生在回合开工时，属于这一回合的过程，随状态行折叠 -->
                  <div v-if="holdsCompact(g)" class="compact-divider" :class="{ open: compactNote!.open }">
                    <button class="cd-head" type="button" :aria-expanded="compactNote!.open" @click="compactNote!.open = !compactNote!.open">
                      <ChevronDown :size="12" class="step-chev" />
                      <span class="cd-label">{{ compactNote!.turns > 0 ? `已压缩更早的 ${compactNote!.turns} 轮对话` : '更早的对话已压缩' }}</span>
                      <span class="cd-hint">{{ compactNote!.open ? '收起摘要' : '查看摘要' }}</span>
                    </button>
                    <pre v-if="compactNote!.open" class="cd-body">{{ compactNote!.summary }}</pre>
                  </div>
                  <div v-if="g.isLive && turnTasks.length" class="task-block" aria-label="任务进度">
                    <div
                      v-for="t in turnTasks"
                      :key="t.id"
                      class="task-item"
                      :class="[t.status, { sub: t.parentId != null }]"
                    >
                      <CircleCheck v-if="t.status === 'done'" :size="12" class="task-ico done" aria-hidden="true" />
                      <CircleDot v-else-if="t.status === 'in_progress'" :size="12" class="task-ico active" aria-hidden="true" />
                      <Circle v-else :size="12" class="task-ico" aria-hidden="true" />
                      <span class="task-title">{{ t.title }}</span>
                    </div>
                  </div>
                  <template v-for="item in processItems(g)" :key="item.key">
                    <!-- 思维链（推理模型）：一轮模型调用的 reasoning，进行中展开、结束后折叠 -->
                    <div
                      v-if="item.kind === 'reasoning'"
                      class="reasoning-block"
                      :class="{ open: isStepOpen(g, item.key) }"
                      @click="stepOpen[item.key] = !isStepOpen(g, item.key)"
                    >
                      <div class="step-head">
                        <ChevronDown :size="12" class="step-chev" />
                        <span class="step-label">思考过程</span>
                      </div>
                      <div v-if="isStepOpen(g, item.key)" class="reasoning-body">{{ item.text }}</div>
                    </div>
                    <div
                      v-else-if="item.kind === 'text'"
                      class="step-block"
                      :class="{ open: isStepOpen(g, item.key) }"
                      @click="stepOpen[item.key] = !isStepOpen(g, item.key)"
                    >
                      <div class="step-head">
                        <ChevronDown :size="12" class="step-chev" />
                        <span class="step-label">中间过程</span>
                      </div>
                      <div v-if="isStepOpen(g, item.key)" class="bubble md step-body" v-html="item.html"></div>
                    </div>
                    <div v-else class="tool-card" :class="[levelClass(item.level), item.status]">
                      <div class="tc-head" @click="toggleCard(item.callId)">
                        <span class="tc-dot"></span>
                        <span class="tc-name">{{ item.name }}</span>
                        <span class="tc-status" :class="item.status">{{ statusText(item.status) }}</span>
                      </div>
                      <div v-if="item.summary" class="tc-summary">{{ item.summary }}</div>
                      <!-- awaiting 态还没有结果：展开时展示参数 JSON——审批前先看清楚将执行什么 -->
                      <div v-if="isCardOpen(item.callId) && (item.detail || item.args)" class="tc-detail">
                        {{ item.detail || prettyArgs(item.args) }}
                      </div>
                      <button
                        v-if="isCardOpen(item.callId) && item.detail.length > 1500"
                        class="tc-more"
                        type="button"
                        @click.stop="fullView = { title: `${item.name} · 输出`, text: item.detail }"
                      >
                        查看全文
                      </button>
                      <div v-if="item.status === 'awaiting'" class="tc-actions">
                        <button class="tc-btn ok" @click.stop="respondApproval(item, 'once')">允许</button>
                        <button class="tc-btn always" @click.stop="respondApproval(item, 'always')">本会话允许</button>
                        <button class="tc-btn no" @click.stop="respondApproval(item, 'deny')">拒绝</button>
                      </div>
                    </div>
                  </template>
                </div>

                <!-- 流式输出 / 实时思维链 / 思考中 / 停止中（只属于 live 回合；有工具在跑时不显示「思考中」，卡片自带状态） -->
                <template v-if="g.isLive && sending">
                  <div v-if="streamingContent" class="bubble streaming md">
                    <span v-html="streamHtml"></span><span v-if="!stopping" class="cursor"></span>
                  </div>
                  <div v-else-if="stopping" class="bubble streaming">已停止</div>
                  <div v-else-if="streamingReasoning" class="reasoning-block live">
                    <div class="step-head">
                      <span class="step-label">思考中</span><span class="cursor"></span>
                    </div>
                    <div class="reasoning-body">{{ reasoningView }}</div>
                  </div>
                  <div v-else-if="!hasActiveCards" class="bubble streaming">
                    <span class="dots">思考中<span>.</span><span>.</span><span>.</span></span><span class="cursor"></span>
                  </div>
                </template>

                <!-- 历史回合最终回复的思维链（live 回合的那段已在过程区）：回复前的折叠块 -->
                <div
                  v-if="g.reply?.reasoning && !g.isLive"
                  class="reasoning-block"
                  :class="{ open: isStepOpen(g, `reasoning_${g.reply.id}`) }"
                  @click="stepOpen[`reasoning_${g.reply.id}`] = !isStepOpen(g, `reasoning_${g.reply.id}`)"
                >
                  <div class="step-head">
                    <ChevronDown :size="12" class="step-chev" />
                    <span class="step-label">思考过程</span>
                  </div>
                  <div v-if="isStepOpen(g, `reasoning_${g.reply.id}`)" class="reasoning-body">{{ g.reply.reasoning }}</div>
                </div>

                <!-- 最终回复 -->
                <div v-if="g.reply" class="bubble-col">
                  <div class="bubble md" v-html="mdHtml(g.reply)"></div>
                  <!-- 知识库问答：本轮检索统计（来自 kb_search 工具结果）+ 引用来源卡 -->
                  <div
                    v-if="kbSummariesFor(g.reply.turn_id).length || kbSourcesByMsg[g.reply.id]?.length"
                    class="kb-answer-extra"
                  >
                    <div v-if="kbSummariesFor(g.reply.turn_id).length" class="kb-turn-stats">
                      <BookOpen :size="11" aria-hidden="true" />
                      <span v-for="(s, i) in kbSummariesFor(g.reply.turn_id)" :key="i">{{ s }}</span>
                    </div>
                    <div v-if="kbSourcesByMsg[g.reply.id]?.length" class="kb-sources">
                      <div class="kb-sources-title">来源（{{ kbSourcesByMsg[g.reply.id].length }}）</div>
                      <button
                        v-for="src in kbSourcesByMsg[g.reply.id]"
                        :key="src.chunkId"
                        type="button"
                        class="kb-source-card"
                        :title="`打开《${src.title}》并定位到片段 #${src.chunkId}`"
                        @click="openKbSource(src)"
                      >
                        <span class="kb-src-top">
                          <span class="kb-src-id">#{{ src.chunkId }}</span>
                          <span class="kb-src-title">{{ src.title }}</span>
                        </span>
                        <span class="kb-src-meta">
                          {{ src.sourceKind === 'url' ? '网页' : src.sourceKind === 'note' ? '速记' : (src.ext || '文件').toUpperCase() }}
                          <template v-if="src.page != null"> · 第 {{ src.page }} 页</template>
                          <template v-if="src.heading"> · {{ src.heading }}</template>
                        </span>
                        <span class="kb-src-excerpt">{{ src.excerpt }}</span>
                      </button>
                    </div>
                  </div>
                  <div class="msg-actions">
                    <button
                      class="msg-copy"
                      :class="{ copied: clippedMsgId === g.reply.id }"
                      type="button"
                      :title="clippedMsgId === g.reply.id ? '已收录到剪藏' : '收录为剪藏文档'"
                      :aria-label="clippedMsgId === g.reply.id ? '已收录到剪藏' : '把这条消息收录为剪藏文档'"
                      :disabled="clipSavingId === g.reply.id"
                      @click="saveMessageClip(g.reply)"
                    >
                      <Check v-if="clippedMsgId === g.reply.id" :size="12" :stroke-width="2.6" />
                      <BookmarkPlus v-else :size="12" :stroke-width="2" />
                    </button>
                    <button
                      class="msg-copy"
                      :class="{ copied: copiedMsgId === g.reply.id }"
                      type="button"
                      :title="copiedMsgId === g.reply.id ? '已复制' : '复制内容'"
                      :aria-label="copiedMsgId === g.reply.id ? '已复制' : '复制这条消息内容'"
                      @click="copyMessage(g.reply)"
                    >
                      <Check v-if="copiedMsgId === g.reply.id" :size="12" :stroke-width="2.6" />
                      <Copy v-else :size="12" :stroke-width="2" />
                    </button>
                  </div>
                </div>

                <!-- 产物卡片（总结之下）：这一回合改了哪些文件；行数是行级 diff 口径，点行用系统默认程序打开 -->
                <div v-if="g.fileChanges.length" class="turn-artifacts">
                  <div class="ta-head">
                    <Files :size="15" class="ta-head-ico" aria-hidden="true" />
                    <span class="ta-title">{{ artifactsTitle(g.fileChanges) }}</span>
                    <span class="ta-total">
                      <b class="ta-add">+{{ artifactsTotals(g.fileChanges)[0] }}</b>
                      <b class="ta-del">−{{ artifactsTotals(g.fileChanges)[1] }}</b>
                    </span>
                  </div>
                  <div class="ta-list">
                    <button
                      v-for="fc in visibleFiles(g)"
                      :key="fc.abs"
                      class="ta-row"
                      type="button"
                      :disabled="fc.kind === 'deleted'"
                      :title="fc.kind === 'deleted' ? `${fc.abs}（已删除）` : `${fc.abs}（点击打开）`"
                      @click="openChangedFile(fc)"
                    >
                      <component :is="FILE_ICONS[fc.kind]" :size="13" class="ta-ico" aria-hidden="true" />
                      <span class="ta-path">{{ fc.path }}</span>
                      <span v-if="fc.from" class="ta-from">← {{ fc.from }}</span>
                      <span v-if="fc.added || fc.removed" class="ta-diff">
                        <b v-if="fc.added" class="ta-add">+{{ fc.added }}</b>
                        <b v-if="fc.removed" class="ta-del">−{{ fc.removed }}</b>
                      </span>
                    </button>
                    <button
                      v-if="!filesOpen[g.key] && g.fileChanges.length > FILE_PREVIEW"
                      class="ta-more"
                      type="button"
                      @click="filesOpen[g.key] = true"
                    >
                      显示全部 {{ g.fileChanges.length }} 个文件
                    </button>
                  </div>
                </div>
              </div>
            </div>
          </template>

          <div v-if="streamError" class="msg ai">
            <div class="ava">X</div>
            <!-- 积分不足（429 insufficient_credits）分流卡片：给去处，不只给报错（#t47） -->
            <div v-if="isInsufficientCredits" class="bubble error insufficient">
              <span class="err-title"><CircleOff :size="13" /> 积分不足</span>
              <span class="insufficient-text">平台积分余额不足，这次对话没能开始。可兑换积分后重试，或改用自备 API Key 的模型。</span>
              <div class="insufficient-actions">
                <button class="tc-btn ok" @click="emit('open-account-settings')">去兑换积分</button>
                <button class="tc-btn" @click="openModelSettings">配置自备 Key</button>
              </div>
            </div>
            <div v-else class="bubble error">
              <span class="err-title">出错了</span>
              {{ streamError }}
            </div>
          </div>
        </template>
      </div>

      <Transition name="jump">
        <button
          v-if="showJumpBtn"
          class="cp-jump"
          title="跳到底部"
          aria-label="跳到底部"
          @click="scrollToBottom(true)"
        >
          <ChevronDown :size="14" :stroke-width="2.2" />
        </button>
      </Transition>
    </div>

    <div ref="inputWrapEl" class="cp-input">
      <!-- 待发附件（ADR 0018）：图片缩略图 / 文件 chip，× 移除 -->
      <div v-if="pendingAttachments.length || attaching" class="attach-chips" aria-label="待发送附件">
        <span v-for="(a, i) in pendingAttachments" :key="a.path" class="attach-chip" :title="a.name">
          <img v-if="a.kind === 'image'" class="attach-thumb" :src="convertFileSrc(a.path)" :alt="a.name" draggable="false" />
          <FileText v-else :size="14" aria-hidden="true" />
          <span class="attach-name">{{ a.name }}</span>
          <span class="attach-size">{{ fmtSize(a.size) }}</span>
          <button class="attach-x" type="button" title="移除" aria-label="移除附件" @click="removeAttachment(i)">
            <X :size="11" />
          </button>
        </span>
        <span v-if="attaching" class="attach-chip busy">上传中…</span>
      </div>
      <!-- 当前会话 token 统计：输入 / 输出 / 缓存 / 缓存率 / 速度 / 上下文比例 -->
      <div v-if="activeSessionId" class="cp-stats">
        <span class="stat"><span class="stat-label">输入</span><b>{{ fmtTokens(activeSession?.tokens_input ?? 0) }}</b></span>
        <span class="stat"><span class="stat-label">输出</span><b>{{ fmtTokens(activeSession?.tokens_output ?? 0) }}</b></span>
        <span class="stat"><span class="stat-label">缓存</span><b>{{ fmtTokens(activeSession?.tokens_cache_read ?? 0) }}</b></span>
        <span class="stat"><span class="stat-label">缓存率</span><b>{{ cacheRate }}%</b></span>
        <span class="stat"><span class="stat-label">速度</span><b>{{ trimZero(tps.toFixed(1)) }} tok/s</b></span>
        <button
          ref="ctxBtnRef"
          v-if="ctxWindow > 0 && ctxUsed > 0"
          class="stat stat-ctx"
          type="button"
          :title="`上下文已用 ${ctxPct}%（~${fmtTokens(ctxUsed)} / ${fmtTokens(ctxWindow)}）`"
          :aria-expanded="ctxPop"
          @click.stop="toggleCtxPop"
        >
          <svg class="ctx-ring" width="12" height="12" viewBox="0 0 12 12" aria-hidden="true">
            <circle cx="6" cy="6" r="4.5" class="ctx-ring-bg" />
            <circle cx="6" cy="6" r="4.5" class="ctx-ring-fg" :stroke-dasharray="ctxRingDash" />
          </svg>
          <b>{{ ctxPct }}%</b>
        </button>
      </div>
      <!-- 上下文详情浮层（点开统计行的上下文比例）：定位在上下文按钮上方 -->
      <Teleport to="body">
        <div
          v-if="ctxPop && ctxWindow > 0 && ctxUsed > 0"
          ref="ctxPopRef"
          class="ctx-pop"
          :style="{ left: ctxPos.x + 'px', bottom: ctxPos.y + 'px' }"
          role="dialog"
          aria-label="上下文使用情况"
          @click.stop
        >
          <div class="ctx-pop-head">
            <span class="ctx-pop-title">上下文已用 <b>{{ ctxPct }}%</b></span>
            <span class="ctx-pop-num">~{{ fmtTokens(ctxUsed) }} / {{ fmtTokens(ctxWindow) }}</span>
          </div>
          <div class="ctx-bar">
            <div class="ctx-bar-fill" :style="{ width: ctxPct + '%' }"></div>
          </div>
          <div v-if="ctxToolTokens > 0" class="ctx-pop-sub" title="工具定义 schema + 历史工具调用与结果（估算 tokens）">
            <span>工具</span>
            <b>~{{ fmtTokens(ctxToolTokens) }} tokens</b>
          </div>
        </div>
      </Teleport>
      <!-- 知识库开启时的明确状态行：检索范围 + 当前降级/增强模式（不反复弹窗警告） -->
      <div v-if="kbOn && activeSessionId" class="cp-kb-status">
        <BookOpen :size="12" aria-hidden="true" />
        <span>本次会话将检索知识库 · {{ kbScopeLabel }}</span>
        <span class="cp-kb-mode" :class="{ hybrid: kbVectorStatus?.hybridAvailable }">{{ kbModeLabel }}</span>
      </div>
      <div class="cp-input-box">
      <textarea
        ref="inputEl"
        v-model="input"
        :disabled="!activeSessionId"
        :placeholder="activeSessionId ? '问我任何事，或粘贴内容进来…（Enter 发送，Shift+Enter 换行）' : '请先新建一个对话'"
        @keydown.enter.exact.prevent="send"
        @input="autosize"
        @paste="onPaste"
      ></textarea>
      <div class="cp-input-bar">
        <button
          class="cp-hbtn cp-attach"
          type="button"
          title="添加附件（图片 / 文本文件；也可拖入输入区或 Ctrl+V 粘贴截图）"
          aria-label="添加附件"
          :disabled="attaching || !activeSessionId"
          @click="pickAttachments"
        >
          <Plus :size="15" :stroke-width="2.2" />
        </button>
        <!-- 权限档快捷切换（§5）：仅可查看 / 每次都问 / 完全权限；知识库模式固定只读 -->
        <div class="perm-sel">
          <Shield :size="13" :stroke-width="2" aria-hidden="true" />
          <AppSelect
            fit-options
            class="perm-app-select"
            :model-value="kbOn ? 'readonly' : permMode"
            :options="permOptions.map((o) => ({ value: o.value, label: o.label, group: '' }))"
            :disabled="sending || kbOn"
            aria-label="AI 权限模式"
            :title="kbOn ? '知识库问答固定为仅可查看（只读工具、不弹审批）' : `AI 权限：${permLabel}`"
            @update:model-value="(v: string) => (permMode = v as typeof permMode)"
          />
        </div>
        <!-- 会话级知识库开关 + 范围选择（全部 / 集合 / 文档）；持久化在 chat_sessions.kb_scope -->
        <div class="cp-kb-ctl" :class="{ on: kbOn }">
          <button
            type="button"
            class="cp-kb-toggle"
            :class="{ on: kbOn }"
            :aria-pressed="kbOn"
            :disabled="sending || !activeSessionId"
            :title="kbOn ? '关闭本会话的知识库检索（下一条消息生效）' : '打开本会话的知识库检索（默认全部资料，下一条消息生效）'"
            @click="toggleKb"
          >
            <BookOpen :size="13" aria-hidden="true" />
            知识库
          </button>
          <AppSelect
            v-if="kbOn"
            class="cp-kb-scope"
            :model-value="kbScopeValue"
            :options="kbScopeOptions"
            :disabled="sending"
            aria-label="知识库问答范围"
            title="本次会话检索的知识库范围"
            @update:model-value="onKbScopeSelect"
          />
        </div>
        <!-- 右组：模型 + 推理等级（点击弹出菜单：模型 / 推理等级） -->
        <div class="model-sel">
          <span class="dotg" :class="{ off: !selectedReady }" :title="readyHint"></span>
          <ModelSelector
            v-if="hasModels"
            :model-value="selectedModel"
            :options="modelOptions"
            :thinking-mode="thinkingMode"
            :disabled="sending"
            @update:model-value="switchModel"
            @update:thinking-mode="setThinkingMode"
          />
          <span v-else class="model-empty" @click="openModelSettings">未配置，去设置</span>
        </div>
        <button v-if="sending && activeTurnId && !stopping" class="send stop" title="立即中断本回合（已执行的操作不回滚）" aria-label="停止" @click="stopTurn">
          <Square :size="11" />
        </button>
        <button v-else-if="stopping" class="send stop" disabled title="正在中断，马上结束" aria-label="正在停止">
          <Square :size="11" />
        </button>
        <button v-else class="send" :disabled="sending || !input.trim() || !activeSessionId" title="发送" aria-label="发送" @click="send">
          <ArrowUp :size="16" :stroke-width="2.4" />
        </button>
      </div>
      </div>
    </div>

    <!-- 新建 / 切换对话下拉菜单 -->
    <Teleport to="body">
      <Transition name="cpmenu">
        <!-- 长输出全文弹层：遮罩点击 / Esc 关闭；正文可选中复制 -->
        <div v-if="fullView" class="cp-full-mask" @click.self="fullView = null">
          <div class="cp-full" role="dialog" aria-modal="true" :aria-label="fullView.title">
            <div class="cp-full-head">
              <span class="cp-full-title">{{ fullView.title }}</span>
              <button class="cp-hbtn" type="button" title="关闭" aria-label="关闭" @click="fullView = null">
                <X :size="15" />
              </button>
            </div>
            <img v-if="fullView.image" class="cp-full-image" :src="fullView.image" :alt="fullView.title" />
            <pre v-else class="cp-full-body">{{ fullView.text }}</pre>
          </div>
        </div>
      </Transition>
      <Transition name="cpmenu">
        <div
          v-if="menuOpen"
          ref="menuRef"
          class="cp-menu"
          :class="{ 'open-up': menuPos.openUp }"
          :style="{ left: menuPos.x + 'px', top: menuPos.y + 'px', width: menuPos.width + 'px' }"
          role="menu"
        >
          <button class="cp-menu-item cp-menu-new" role="menuitem" @click="onNewSession">
            <Plus :size="14" :stroke-width="2.2" />
            新建对话
          </button>
          <div class="cp-menu-sep"></div>
          <div v-if="visibleSessions.length === 0" class="cp-menu-empty">当前工作区还没有对话</div>
          <div v-else class="cp-menu-list">
            <div
              v-for="s in visibleSessions"
              :key="s.id"
              class="cp-menu-sess"
              :class="{ on: s.id === activeSessionId }"
              role="menuitem"
              @click="onPickSession(s.id)"
            >
              <BookOpen v-if="s.kb_scope" class="cp-menu-kb-mark" :size="11" :stroke-width="2" aria-label="知识库问答" />
              <span class="cp-menu-sess-title" :title="s.title">{{ s.title }}</span>
              <button class="cp-menu-del" title="删除对话" @click.stop="deleteSession(s.id)">
                <X :size="12" />
              </button>
            </div>
          </div>
        </div>
      </Transition>
    </Teleport>
  </div>
</template>

<style scoped>
.chat-panel {
  position: relative;
  flex: 0 0 auto;
  min-width: 0;
  height: 100%;
  width: 100%;
  display: flex;
  flex-direction: column;
  background: var(--bg-chat-panel);
  border-left: 1px solid var(--border-soft);
  border-top-left-radius: var(--radius-lg);
  border-bottom-left-radius: var(--radius-lg);
  box-shadow: -6px 0 24px rgba(38, 35, 29, 0.06);
  overflow: hidden;
}
/* 左侧停靠：镜像圆角与阴影 */
.chat-panel.side-left {
  border-left: none;
  border-right: 1px solid var(--border-soft);
  border-top-left-radius: 0;
  border-bottom-left-radius: 0;
  border-top-right-radius: var(--radius-lg);
  border-bottom-right-radius: var(--radius-lg);
  box-shadow: 6px 0 24px rgba(38, 35, 29, 0.06);
}
/* 顶部停靠：只保留下圆角与下方阴影 */
.chat-panel.side-top {
  border-left: none;
  border-top: none;
  border-bottom: 1px solid var(--border-soft);
  border-top-left-radius: 0;
  border-top-right-radius: 0;
  border-bottom-left-radius: var(--radius-lg);
  border-bottom-right-radius: var(--radius-lg);
  box-shadow: 0 6px 24px rgba(38, 35, 29, 0.06);
}
/* 底部停靠：只保留上圆角与上方阴影 */
.chat-panel.side-bottom {
  border-left: none;
  border-bottom: none;
  border-top: 1px solid var(--border-soft);
  border-bottom-left-radius: 0;
  border-bottom-right-radius: 0;
  border-top-left-radius: var(--radius-lg);
  border-top-right-radius: var(--radius-lg);
  box-shadow: 0 -6px 24px rgba(38, 35, 29, 0.06);
}

/* 独立窗口形态：外层 ChatWindow 负责圆角/描边/落影与玻璃底，这里去掉抽屉自带的
   左侧描边与单侧圆角（避免双重边框）。必须排在四个方位规则之后——同为两类选择器，
   靠后才赢得过 .chat-panel.side-* 的描边与圆角 */
.chat-panel.mode-window,
.chat-panel.mode-window.side-left,
.chat-panel.mode-window.side-top,
.chat-panel.mode-window.side-bottom {
  border: none;
  border-radius: 0;
  box-shadow: none;
  background: transparent;
}

/* 侧栏「AI 助手」视图形态：作为视图右栏平铺，去抽屉的浮卡观感（描边/圆角/落影）；
   底色用主题化玻璃 --frost-surface（与工作台卡片同观感）而非 --bg-chat-panel——
   后者在亮色主题下是 97% 死白，嵌在暗色壁纸上极其突兀（用户反馈） */
.chat-panel.mode-view,
.chat-panel.mode-view.side-left,
.chat-panel.mode-view.side-top,
.chat-panel.mode-view.side-bottom {
  border: none;
  border-radius: 0;
  /* 左上角与其他面板一致的圆角（抽屉/卡片同为 radius-lg），其余角随视图贴边保持直角 */
  border-top-left-radius: var(--radius-lg);
  box-shadow: none;
  background: var(--frost-surface);
}

/* 拖拽手柄：水平方位（左右）在侧边，垂直方位（上下）在底边/顶边 */
.resize-h {
  position: absolute;
  z-index: 10;
}
.chat-panel.side-right .resize-h {
  left: -3px;
  top: 0;
  bottom: 0;
  width: 6px;
  cursor: col-resize;
}
.chat-panel.side-left .resize-h {
  right: -3px;
  top: 0;
  bottom: 0;
  width: 6px;
  cursor: col-resize;
}
.chat-panel.side-top .resize-h {
  left: 0;
  right: 0;
  bottom: -3px;
  height: 6px;
  cursor: row-resize;
}
.chat-panel.side-bottom .resize-h {
  left: 0;
  right: 0;
  top: -3px;
  height: 6px;
  cursor: row-resize;
}
.resize-h:hover::after {
  content: "";
  position: absolute;
  background: var(--brand-500);
  border-radius: 2px;
  opacity: 0.6;
}
.chat-panel.side-right .resize-h:hover::after {
  left: 2px;
  top: 0;
  bottom: 0;
  width: 2px;
}
.chat-panel.side-left .resize-h:hover::after {
  right: 2px;
  top: 0;
  bottom: 0;
  width: 2px;
}
.chat-panel.side-top .resize-h:hover::after {
  top: 2px;
  left: 0;
  right: 0;
  height: 2px;
}
.chat-panel.side-bottom .resize-h:hover::after {
  bottom: 2px;
  left: 0;
  right: 0;
  height: 2px;
}

.cp-header {
  height: 46px;
  flex: 0 0 46px;
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 0 10px;
  border-bottom: 1px solid var(--border-soft);
}
.cp-add {
  flex: 0 0 auto;
  color: var(--text-2);
  border: 1px solid var(--border-soft);
  background: var(--bg-card-soft);
}
.cp-add:hover,
.cp-add.open {
  background: var(--brand-50);
  color: var(--brand-500);
  border-color: color-mix(in srgb, var(--brand-500) 35%, transparent);
}
.cp-title {
  flex: 1;
  min-width: 0;
  display: flex;
  align-items: center;
  font-size: 0.875rem;
  font-weight: 650;
  color: var(--text-1);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.cp-spacer {
  flex: 0;
}
.model-sel {
  margin-left: auto;
  display: flex;
  align-items: center;
  gap: 4px;
  height: 28px;
  font-size: 0.75rem;
  color: var(--text-2);
  background: transparent;
  border: none;
  border-radius: var(--radius-sm);
  padding: 0;
  max-width: 260px;
  min-width: 0;
}
/* 权限档（左组）：盾牌图标 + 纯文字下拉，参考图样式 */
.perm-sel {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  height: 28px;
  color: var(--text-2);
  font-size: 0.78rem;
  flex: none;
  min-width: 0;
}
.perm-sel :deep(.perm-app-select) {
  height: 24px;
  min-height: 24px;
  padding: 0 2px;
  border: none;
  background: transparent;
  font-size: 0.78rem;
  gap: 2px;
  flex: none;
}
.perm-sel :deep(.perm-app-select:hover) {
  background: var(--bg-card-soft);
}
.model-empty {
  font-size: 0.75rem;
  color: var(--brand-500);
  cursor: pointer;
  white-space: nowrap;
}
.dotg {
  width: 7px;
  height: 7px;
  border-radius: 50%;
  background: var(--c-green-ink);
  flex-shrink: 0;
}
.dotg.off {
  background: var(--text-3);
}
.cp-hbtn {
  width: 26px;
  height: 26px;
  border: none;
  background: transparent;
  border-radius: var(--radius-sm);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  color: var(--text-3);
  cursor: pointer;
}
.cp-hbtn:hover {
  background: var(--bg-card-soft);
  color: var(--text-1);
}

/* ---- 新建 / 切换对话下拉菜单 ---- */
.cp-menu {
  position: fixed;
  z-index: 320;
  padding: 6px;
  background: var(--bg-card);
  border: 1px solid var(--border-soft);
  border-radius: var(--radius-md);
  box-shadow: var(--shadow-dock);
  -webkit-backdrop-filter: var(--popover-filter);
  backdrop-filter: var(--popover-filter);
}
.cp-menu-new {
  display: flex;
  align-items: center;
  gap: 8px;
  width: 100%;
  padding: 8px 12px;
  border: none;
  border-radius: var(--radius-sm);
  background: transparent;
  color: var(--brand-500);
  font-size: 0.8125rem;
  font-weight: 600;
  font-family: inherit;
  text-align: left;
  cursor: pointer;
  transition: background 0.12s;
}
.cp-menu-new:hover {
  background: var(--brand-50);
}
.cp-menu-sep {
  height: 1px;
  margin: 6px 4px;
  background: var(--border-soft);
}
.cp-menu-empty {
  padding: 10px 12px;
  font-size: 0.75rem;
  color: var(--text-4);
  text-align: center;
}
.cp-menu-list {
  max-height: 320px;
  overflow-y: auto;
}
.cp-menu-sess {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 7px 8px 7px 12px;
  border-radius: var(--radius-sm);
  cursor: pointer;
  color: var(--text-2);
  transition: background 0.12s, color 0.12s;
}
.cp-menu-sess:hover {
  background: var(--bg-card-soft);
  color: var(--text-1);
}
.cp-menu-sess.on {
  background: var(--brand-50);
  color: var(--brand-500);
}
.cp-menu-kb-mark {
  flex: none;
  color: var(--brand-500);
}
.cp-menu-sess-title {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-size: 0.8125rem;
}
.cp-menu-del {
  width: 20px;
  height: 20px;
  flex: 0 0 auto;
  border: none;
  background: transparent;
  border-radius: 5px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  color: var(--text-4);
  cursor: pointer;
  opacity: 0;
  transition: opacity 0.12s, color 0.12s, background 0.12s;
}
.cp-menu-sess:hover .cp-menu-del {
  opacity: 1;
}
.cp-menu-del:hover {
  background: var(--bg-card-solid);
  color: var(--c-red-ink);
}
.cpmenu-enter-active,
.cpmenu-leave-active {
  transition: opacity 0.12s ease-out, transform 0.12s ease-out;
}
.cpmenu-enter-from,
.cpmenu-leave-to {
  opacity: 0;
  transform: scale(0.96);
}

.cp-body-wrap {
  position: relative;
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
}
.cp-body {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  padding: 14px 12px 10px;
  display: flex;
  flex-direction: column;
  gap: 12px;
  /* 对话内容允许鼠标滑动选中复制（全局 body 默认禁选，这里单独放开） */
  -webkit-user-select: text;
  user-select: text;
}
/* 「跳到底部」悬浮按钮：内容区不在底部时出现 */
.cp-jump {
  position: absolute;
  right: 12px;
  bottom: 10px;
  width: 28px;
  height: 28px;
  border-radius: 50%;
  border: 1px solid var(--border-soft);
  background: var(--frost-surface);
  color: var(--text-2);
  display: flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  box-shadow: var(--shadow-card);
  z-index: 5;
  transition: background 150ms ease-out, color 150ms ease-out;
}
.cp-jump:hover {
  background: var(--brand-50);
  color: var(--brand-500);
}
.jump-enter-active,
.jump-leave-active {
  transition: opacity 0.18s ease-out, transform 0.18s ease-out;
}
.jump-enter-from,
.jump-leave-to {
  opacity: 0;
  transform: translateY(6px);
}
.cp-empty {
  flex: 1;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 10px;
  color: var(--text-3);
  font-size: 0.8125rem;
}
.cp-empty svg {
  color: var(--text-3);
  opacity: 0.6;
}
.cp-empty-btn {
  border: none;
  background: var(--brand-500);
  color: var(--text-on-accent);
  font-size: 0.78125rem;
  font-weight: 600;
  border-radius: var(--radius-pill);
  padding: 7px 18px;
  cursor: pointer;
}
.cp-empty-sub {
  font-size: 0.75rem;
  color: var(--text-4);
  max-width: 240px;
  text-align: center;
  line-height: 1.5;
}
.msg {
  display: flex;
  align-items: flex-start;
  gap: 9px;
  max-width: 92%;
}
.msg.user {
  align-self: flex-end;
  flex-direction: row-reverse;
}
.msg .ava {
  width: 26px;
  height: 26px;
  border-radius: var(--radius-sm);
  flex: 0 0 26px;
  display: flex;
  align-items: center;
  justify-content: center;
  font-size: 0.75rem;
  font-weight: 700;
}
.msg.ai .ava {
  /* AI 回复：头像顶部与气泡内首行文字顶部对齐（气泡 padding-top 为 9px） */
  margin-top: 9px;
}
.msg.user .ava {
  /* 用户消息：头像贴气泡顶部 */
  margin-top: 0;
}
.msg.user .ava {
  background: var(--brand-50);
  color: var(--brand-500);
}
.msg.ai .ava {
  background: linear-gradient(135deg, var(--brand-500), #a78bfa);
  color: #fff;
}
.bubble {
  min-width: 0;
  padding: 9px 12px;
  border-radius: 11px;
  font-size: 0.8125rem;
  line-height: 1.55;
  color: var(--text-1);
  white-space: pre-wrap;
  word-break: break-word;
  overflow-wrap: anywhere;
}
/* 气泡列：气泡 + 下方复制钮纵向排布（用户消息整体右对齐） */
.bubble-col {
  display: flex;
  flex-direction: column;
  gap: 3px;
  min-width: 0;
  max-width: 100%;
}
.msg.user .bubble-col {
  align-items: flex-end;
}
.bubble-col .bubble {
  max-width: 100%;
}
.msg-actions {
  display: flex;
  align-items: center;
  gap: 2px;
}
/* 复制 / 剪藏钮：默认隐藏，悬停对应消息行才浮现；点后短暂变主题色对勾 */
.msg-copy {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 20px;
  height: 20px;
  border: none;
  border-radius: 5px;
  background: transparent;
  color: var(--text-4);
  cursor: pointer;
  opacity: 0;
  transition: opacity 120ms, color 120ms;
}
.msg:hover .msg-copy,
.msg-copy:focus-visible {
  opacity: 1;
}
.msg-copy:hover {
  color: var(--text-2);
  background: var(--bg-card-soft);
}
.msg-copy.copied {
  color: var(--brand-500);
  opacity: 1;
}
.msg.user .bubble {
  background: var(--brand-500);
  color: var(--text-on-accent);
  border-top-right-radius: 4px;
}
.msg.ai .bubble {
  /* AI 回复不加底色与边框，直接在对话流上呈现（用户气泡保留品牌色框）；横向内边距归零，
     正文左缘与状态行 / 产物卡片对齐 */
  background: transparent;
  border: 0;
  padding: 9px 0;
}
/* 出错气泡是例外：淡红底 + 红边，一眼区分于正文（特异性要压过上面那条，此前 .bubble.error
   的底色一直被 .msg.ai .bubble 盖住） */
.msg.ai .bubble.error {
  background: color-mix(in srgb, var(--c-red-soft) 30%, var(--bg-card-solid));
  border: 1px solid var(--c-red-soft);
  border-top-left-radius: 4px;
  padding: 9px 12px;
}
/* AI 回复的 Markdown 渲染：区块元素重新换行布局，代码块等独立展示 */
.bubble.md {
  white-space: normal;
}
.bubble.md :deep(h1),
.bubble.md :deep(h2),
.bubble.md :deep(h3),
.bubble.md :deep(h4) {
  color: var(--text-1);
  margin: 12px 0 6px;
  line-height: 1.4;
}
.bubble.md :deep(h1) { font-size: 1.125rem; }
.bubble.md :deep(h2) { font-size: 1rem; }
.bubble.md :deep(h3) { font-size: 0.90625rem; }
.bubble.md :deep(h4) { font-size: 0.84375rem; }
.bubble.md :deep(p) {
  margin: 6px 0;
}
/* 首元素去掉上外边距：让首行文字从气泡内边距处开始，与头像顶部对齐。
   注意：必须用「元素 + :first-child」形式，`:deep(:first-child)` 会被编译器
   编译成无 scoped 前缀的裸全局规则，造成全局污染与两侧不对称 */
.bubble.md :deep(p:first-child),
.bubble.md :deep(h1:first-child),
.bubble.md :deep(h2:first-child),
.bubble.md :deep(h3:first-child),
.bubble.md :deep(h4:first-child),
.bubble.md :deep(ul:first-child),
.bubble.md :deep(ol:first-child),
.bubble.md :deep(pre:first-child),
.bubble.md :deep(blockquote:first-child),
.bubble.md :deep(table:first-child),
.bubble.md :deep(.code-block:first-child) {
  margin-top: 0;
}
/* 流式输出时文字包在 span 内：span 内首段同样去掉上外边距 */
.bubble.md :deep(span:first-child p:first-child),
.bubble.md :deep(span:first-child h1:first-child),
.bubble.md :deep(span:first-child h2:first-child),
.bubble.md :deep(span:first-child h3:first-child),
.bubble.md :deep(span:first-child h4:first-child),
.bubble.md :deep(span:first-child ul:first-child),
.bubble.md :deep(span:first-child ol:first-child),
.bubble.md :deep(span:first-child pre:first-child),
.bubble.md :deep(span:first-child blockquote:first-child),
.bubble.md :deep(span:first-child table:first-child),
.bubble.md :deep(span:first-child .code-block:first-child) {
  margin-top: 0;
}
.bubble.md :deep(ul),
.bubble.md :deep(ol) {
  padding-left: 22px;
  margin: 6px 0;
}
.bubble.md :deep(ul) { list-style: disc; }
.bubble.md :deep(ol) { list-style: decimal; }
.bubble.md :deep(li) {
  margin: 2px 0;
}
/* 行内 code（反引号） */
.bubble.md :deep(code) {
  background: var(--code-inline-bg);
  color: var(--code-inline-fg);
  border-radius: 5px;
  padding: 1px 6px;
  font-size: 0.75rem;
  font-family: var(--font-mono, ui-monospace, 'Cascadia Code', Consolas, monospace);
  word-break: break-all;
}
/* 代码块：深色框 + 头部语言标签 + 复制按钮（贴近主流 AI 对话展示方式） */
.bubble.md :deep(.code-block) {
  margin: 8px 0;
  max-width: 100%;
  border: 1px solid var(--code-border);
  border-radius: 8px;
  background: var(--bg-code);
  overflow: hidden;
}
.bubble.md :deep(.code-block-head) {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 6px 10px 6px 12px;
  background: var(--bg-code-head);
  border-bottom: 1px solid var(--code-border);
}
.bubble.md :deep(.code-lang) {
  font-size: 0.6875rem;
  font-weight: 600;
  letter-spacing: 0.03em;
  color: var(--code-text-dim);
  text-transform: lowercase;
}
.bubble.md :deep(.code-copy) {
  border: 1px solid var(--code-border);
  background: transparent;
  color: var(--code-text-dim);
  font-size: 0.6875rem;
  font-family: inherit;
  border-radius: 5px;
  padding: 2px 8px;
  cursor: pointer;
  transition: color 0.12s, border-color 0.12s, background 0.12s;
}
.bubble.md :deep(.code-copy:hover) {
  color: var(--code-text);
  border-color: color-mix(in srgb, var(--code-text-dim) 60%, transparent);
}
.bubble.md :deep(.code-copy.copied) {
  color: var(--c-green-ink);
  border-color: color-mix(in srgb, var(--c-green-ink) 50%, transparent);
}
.bubble.md :deep(.code-pre) {
  margin: 0;
  padding: 12px 14px;
  overflow-x: auto;
  background: transparent;
  border: none;
  border-radius: 0;
}
.bubble.md :deep(.code-code) {
  display: block;
  background: transparent;
  border: none;
  padding: 0;
  color: var(--code-text);
  font-size: 0.78125rem;
  line-height: 1.55;
  font-family: var(--font-mono, ui-monospace, 'Cascadia Code', Consolas, monospace);
  white-space: pre;
  word-break: normal;
}
.bubble.md :deep(blockquote) {
  border-left: 3px solid var(--brand-500);
  padding-left: 10px;
  color: var(--text-3);
  margin: 6px 0;
}
.bubble.md :deep(a) {
  color: var(--brand-500);
  text-decoration: underline;
}
.bubble.md :deep(hr) {
  border: none;
  border-top: 1px solid var(--border-soft);
  margin: 12px 0;
}
.bubble.md :deep(table) {
  border-collapse: collapse;
  margin: 8px 0;
  display: block;
  overflow-x: auto;
}
.bubble.md :deep(th),
.bubble.md :deep(td) {
  border: 1px solid var(--border-soft);
  padding: 5px 9px;
  font-size: 0.78125rem;
}
.bubble.md :deep(strong) { font-weight: 700; }
.bubble.md :deep(em) { font-style: italic; }
.bubble.md :deep(img) {
  max-width: 100%;
  border-radius: var(--radius-sm);
}
.bubble.streaming {
  color: var(--text-2);
}
.cursor {
  display: inline-block;
  width: 7px;
  height: 14px;
  background: var(--brand-500);
  margin-left: 2px;
  vertical-align: -2px;
  animation: blink 1s steps(1) infinite;
  border-radius: 1px;
}
@keyframes blink {
  50% { opacity: 0; }
}
.dots span {
  animation: dot 1.2s infinite;
}
.dots span:nth-child(2) { animation-delay: 0.2s; }
.dots span:nth-child(3) { animation-delay: 0.4s; }
@keyframes dot {
  0%, 60%, 100% { opacity: 0.2; }
  30% { opacity: 1; }
}
.err-title {
  display: block;
  font-weight: 600;
  color: var(--c-red-ink);
  margin-bottom: 3px;
}

/* ---- 平台剩余积分徽标（#t47） ---- */
.cp-credits {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  flex: 0 0 auto;
  padding: 2px 9px;
  font-size: 0.71875rem;
  font-weight: 600;
  border-radius: 999px;
  border: 1px solid color-mix(in srgb, var(--brand-500) 30%, transparent);
  background: color-mix(in srgb, var(--brand-500) 10%, var(--bg-card-solid));
  color: var(--text-2);
  cursor: pointer;
  white-space: nowrap;
}
.cp-credits:hover {
  border-color: color-mix(in srgb, var(--brand-500) 55%, transparent);
  color: var(--text-1);
}
.cp-credits.low {
  border-color: var(--c-red-soft);
  background: color-mix(in srgb, var(--c-red-soft) 25%, var(--bg-card-solid));
  color: var(--c-red-ink);
}

/* 积分不足分流卡片（#t47）：标题下给一句去向说明 + 两个按钮 */
.bubble.error.insufficient {
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.insufficient .err-title {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  margin-bottom: 0;
}
.insufficient-text {
  font-size: 0.8125rem;
  line-height: 1.55;
  color: var(--text-2);
}
.insufficient-actions {
  display: flex;
  gap: 8px;
}

/* ---- 当前会话 token 统计行（置于输入区内、紧贴输入框上方） ---- */
.cp-stats {
  display: flex;
  align-items: center;
  gap: 6px;
  overflow-x: auto;
  scrollbar-width: none;
}
.cp-stats::-webkit-scrollbar {
  display: none;
}
.cp-stats .stat {
  flex: 0 0 auto;
  display: inline-flex;
  align-items: baseline;
  gap: 4px;
  padding: 2px 8px;
  border-radius: var(--radius-pill);
  background: var(--bg-card-soft);
  border: 1px solid var(--border-soft);
  font-size: 0.6875rem;
  color: var(--text-4);
}
.cp-stats .stat b {
  font-size: 0.71875rem;
  font-weight: 600;
  color: var(--text-3);
  font-variant-numeric: tabular-nums;
}
.cp-stats .stat-label {
  color: var(--text-4);
}

.cp-input {
  position: relative;
  flex: 0 0 auto;
  border-top: 1px solid var(--border-soft);
  padding: 10px 12px;
  display: flex;
  flex-direction: column;
  gap: 8px;
  background: var(--bg-card);
}
/* ---- 当前上下文比例（统计行圆环 + 点开详情浮层） ---- */
.stat-ctx {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  cursor: pointer;
  font-family: inherit;
}
.stat-ctx:hover {
  background: var(--bg-card);
}
.ctx-ring {
  flex: none;
  transform: rotate(-90deg);
}
.ctx-ring-bg {
  fill: none;
  stroke: var(--border-soft);
  stroke-width: 2;
}
.ctx-ring-fg {
  fill: none;
  stroke: var(--brand-500);
  stroke-width: 2;
  stroke-linecap: round;
}
.ctx-pop {
  position: fixed;
  z-index: 330;
  width: max-content;
  min-width: 200px;
  max-width: 280px;
  padding: 10px 12px;
  border: 1px solid var(--border-soft);
  border-radius: var(--radius-md);
  background: var(--bg-card);
  box-shadow: var(--shadow-dock);
  /* 背景口径与模型下拉（ModelSelector .ms-pop）一致：半透明底 + 毛玻璃模糊 */
  -webkit-backdrop-filter: var(--popover-filter);
  backdrop-filter: var(--popover-filter);
}
.ctx-pop-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  margin-bottom: 8px;
}
.ctx-pop-title {
  font-size: 0.78rem;
  color: var(--text-2);
}
.ctx-pop-title b {
  color: var(--text-1);
  font-weight: 700;
}
.ctx-pop-num {
  font-size: 0.78rem;
  color: var(--text-2);
  font-variant-numeric: tabular-nums;
}
.ctx-bar {
  height: 6px;
  border-radius: 999px;
  background: var(--bg-card-soft);
  overflow: hidden;
}
.ctx-bar-fill {
  height: 100%;
  border-radius: 999px;
  background: linear-gradient(90deg, var(--brand-500), color-mix(in srgb, var(--brand-500) 70%, var(--c-blue, #3b82f6)));
  transition: width 0.2s ease;
}
.ctx-pop-sub {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  margin-top: 8px;
  padding-top: 6px;
  border-top: 1px dashed var(--border-soft);
  font-size: 0.72rem;
  color: var(--text-3);
}
.ctx-pop-sub b {
  color: var(--text-2);
  font-weight: 600;
  font-variant-numeric: tabular-nums;
}
/* 输入框整体（textarea + 底部工具条都在这个圆角框内） */
.cp-input-box {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 10px 10px 8px;
  background: var(--input-bg);
  border: 1px solid var(--border-soft);
  border-radius: 14px;
  transition: border-color 150ms ease-out, box-shadow 150ms ease-out;
}
.cp-input-box:focus-within {
  border-color: var(--brand-500);
  box-shadow: 0 0 0 3px var(--brand-glow);
}
.cp-input textarea {
  width: 100%;
  height: 52px;
  min-height: 40px;
  max-height: 132px;
  resize: none;
  background: transparent;
  border: none;
  border-radius: 0;
  padding: 2px 4px 0;
  font-size: 0.8125rem;
  font-family: inherit;
  color: var(--text-1);
  outline: none;
}
.cp-input textarea:focus {
  border-color: transparent;
  box-shadow: none;
}
.cp-input-bar {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 0 2px;
}
/* 生成中的进行中动效落在停止键上：方块图标脉冲呼吸（进行中一眼可见），
   不再需要「生成中…」文字提示；系统「减少动态效果」时被 style.css 全局降级 */
.send.stop svg {
  animation: stop-pulse 1.1s ease-in-out infinite;
}
@keyframes stop-pulse {
  0%, 100% {
    opacity: 1;
    transform: scale(1);
  }
  50% {
    opacity: 0.35;
    transform: scale(0.8);
  }
}
.send.stop {
  background: var(--c-red);
}
/* 发送：圆形上箭头按钮（参考 DSH 输入框样式）；靠右由 .model-sel 的 margin-left:auto 推 */
.send {
  margin-left: 0;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 32px;
  height: 32px;
  flex: none;
  font-size: 0.78125rem;
  font-weight: 600;
  color: var(--text-on-accent);
  background: var(--brand-500);
  border: none;
  border-radius: 50%;
  padding: 0;
  cursor: pointer;
  transition: opacity 150ms, transform 150ms, background 150ms;
}
.send:active {
  transform: scale(0.96);
}
.send:disabled {
  opacity: 0.5;
  cursor: default;
}

/* ---- 回合展示（对齐 DSH，2026-12-31）：状态行 / 可折叠过程 / 产物卡片 ---- */
/* 回合列：状态行、过程、产物、回复纵向排布、共用一个头像；列全宽让产物卡片能撑开 */
.turn-col {
  display: flex;
  flex-direction: column;
  gap: 6px;
  min-width: 0;
  width: 100%;
}
/* 回复气泡与流式气泡随内容宽（列全宽后 flex 默认 stretch 会把气泡拉成整行） */
.turn-col > .bubble,
.turn-col > .bubble-col {
  align-self: flex-start;
  max-width: 100%;
}
/* 有状态行的回合：头像对齐状态行而不是气泡内首行 */
.turn-group:has(> .turn-col > .turn-status) > .ava {
  margin-top: 2px;
}
.turn-status {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  align-self: flex-start;
  max-width: 100%;
  padding: 3px 8px 3px 6px;
  border: 0;
  border-radius: var(--radius-sm);
  background: none;
  color: var(--text-3);
  font-size: 0.75rem;
  font-family: inherit;
  cursor: pointer;
  user-select: none;
  transition: background 0.12s ease, color 0.12s ease;
}
.turn-status:hover {
  background: var(--bg-card-soft);
  color: var(--text-2);
}
.turn-status .ts-text {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.turn-status .step-chev {
  flex: none;
  transition: transform 0.15s ease;
}
.turn-status .step-chev.open {
  transform: rotate(180deg);
}
.turn-group.error .turn-status {
  color: var(--c-red-ink);
}
.turn-group.error .turn-status:hover {
  color: var(--c-red-ink);
}
/* 进行中的呼吸点 */
.ts-pulse {
  flex: none;
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: var(--brand-500);
  animation: ts-pulse 1.2s ease-in-out infinite;
}
@keyframes ts-pulse {
  0%,
  100% {
    opacity: 1;
  }
  50% {
    opacity: 0.25;
  }
}
/* 执行过程区：左侧引导线标明归属状态行 */
.turn-process {
  display: flex;
  flex-direction: column;
  gap: 6px;
  min-width: 0;
  padding-left: 8px;
  border-left: 2px solid var(--border-soft);
}
/* 思维链块（推理模型）：比中间过程更弱化——左侧细线 + 浅灰小字、纯文本 pre-wrap；进行中展开、结束折叠 */
.reasoning-block {
  min-width: 0;
  padding: 2px 0 2px 10px;
  border-left: 2px solid var(--border-soft);
  cursor: pointer;
  user-select: none;
}
.reasoning-block .step-chev {
  transition: transform 0.15s ease;
}
.reasoning-block.open .step-chev {
  transform: rotate(180deg);
}
.reasoning-block .step-label {
  color: var(--text-4);
}
.reasoning-body {
  margin-top: 4px;
  font-size: 0.71875rem;
  line-height: 1.6;
  color: var(--text-3);
  white-space: pre-wrap;
  word-break: break-word;
  max-height: 260px;
  overflow-y: auto;
  user-select: text;
  cursor: auto;
}
/* 实时「思考中」：不可折叠，标题旁光标闪烁 */
.reasoning-block.live {
  cursor: default;
}
.reasoning-block.live .cursor {
  height: 11px;
  width: 6px;
  margin-left: 4px;
  vertical-align: -1px;
}
/* 产物卡片：已编辑 N 个文件 +a −b → 文件行（路径 + 增删行数，点行打开） */
.turn-artifacts {
  min-width: 0;
  border: 1px solid var(--border-soft);
  border-radius: var(--radius-lg);
  background: var(--bg-card-soft);
  padding: 8px 6px 6px 10px;
  font-size: 0.75rem;
}
.ta-head {
  display: flex;
  align-items: center;
  gap: 8px;
  padding-right: 4px;
  color: var(--text-1);
  font-weight: 600;
}
.ta-head-ico {
  flex: none;
  color: var(--c-blue);
}
.ta-title {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.ta-total {
  margin-left: auto;
  flex: none;
  display: inline-flex;
  gap: 6px;
  font-size: 0.6875rem;
  font-weight: 600;
  font-variant-numeric: tabular-nums;
}
.ta-add {
  color: var(--c-green-ink);
  font-weight: 600;
}
.ta-del {
  color: var(--c-red-ink);
  font-weight: 600;
}
.ta-list {
  margin-top: 4px;
  display: flex;
  flex-direction: column;
  gap: 1px;
}
.ta-row {
  display: flex;
  align-items: center;
  gap: 7px;
  width: 100%;
  min-width: 0;
  padding: 4px 6px;
  border: 0;
  border-radius: var(--radius-sm);
  background: none;
  color: var(--text-2);
  font-size: 0.75rem;
  font-family: inherit;
  text-align: left;
  cursor: pointer;
}
.ta-row:hover {
  background: var(--brand-50);
  color: var(--text-1);
}
.ta-row:disabled {
  cursor: default;
  color: var(--text-4);
}
.ta-row:disabled:hover {
  background: none;
}
.ta-ico {
  flex: none;
  color: var(--c-blue);
}
.ta-row:disabled .ta-ico {
  color: var(--text-4);
}
.ta-path {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.ta-from {
  flex: none;
  max-width: 40%;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--text-4);
  font-size: 0.6875rem;
}
.ta-diff {
  flex: none;
  display: inline-flex;
  gap: 5px;
  font-size: 0.6875rem;
  font-variant-numeric: tabular-nums;
}
.ta-more {
  align-self: flex-start;
  margin-top: 2px;
  padding: 2px 6px;
  border: 0;
  background: none;
  color: var(--brand-500);
  font-size: 0.6875rem;
  font-family: inherit;
  cursor: pointer;
}
.ta-more:hover {
  text-decoration: underline;
}

/* ---- Agent 工具时间线（#t46）---- */
/* 任务进度块（ADR 0018）：模型自己列的清单，用户一眼看到走到哪一步 */
.task-block {
  display: flex;
  flex-direction: column;
  gap: 2px;
  padding: 6px 10px;
  border: 1px solid var(--border-soft);
  border-radius: var(--radius-sm);
  background: var(--bg-card-soft);
}
.task-item {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 0.75rem;
  color: var(--text-2);
}
.task-item.sub {
  padding-left: 18px;
}
.task-ico {
  flex: none;
  color: var(--text-4);
}
.task-ico.active {
  color: var(--brand-500);
}
.task-ico.done {
  color: var(--c-green);
}
.task-item.done .task-title {
  color: var(--text-4);
  text-decoration: line-through;
}
.task-title {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
/* 中间过程折叠块（0.9.0）：一行摘要头 + 展开正文，保留多轮叙述又不占空间 */
.step-block {
  border: 1px dashed var(--border-soft);
  border-radius: var(--radius-sm);
  padding: 5px 10px;
  min-width: 0;
  cursor: pointer;
  user-select: none;
}
.step-head {
  display: flex;
  align-items: center;
  gap: 5px;
  font-size: 0.6875rem;
  color: var(--text-3);
}
.step-chev {
  flex: none;
  transition: transform 0.15s ease;
}
.step-block.open .step-chev {
  transform: rotate(180deg);
}
.step-body {
  margin-top: 6px;
  cursor: auto;
  user-select: text;
}
/* 压缩分隔卡片（2026-12-30）：标出 AI 的记忆边界，点开看模型拿到的摘要 */
.compact-divider {
  border: 1px dashed var(--border-soft);
  border-radius: var(--radius-sm);
  min-width: 0;
}
.cd-head {
  display: flex;
  align-items: center;
  gap: 6px;
  width: 100%;
  padding: 5px 10px;
  background: none;
  border: 0;
  color: var(--text-3);
  font-size: 0.6875rem;
  cursor: pointer;
  user-select: none;
}
.cd-label {
  flex: 1;
  min-width: 0;
  text-align: left;
}
.cd-hint {
  flex: none;
  opacity: 0.75;
}
.compact-divider .step-chev {
  flex: none;
  transition: transform 0.15s ease;
}
.compact-divider.open .step-chev {
  transform: rotate(180deg);
}
.cd-body {
  margin: 0;
  padding: 0 10px 8px;
  font-family: inherit;
  font-size: 0.75rem;
  line-height: 1.5;
  color: var(--text-2);
  white-space: pre-wrap;
  word-break: break-word;
  max-height: 220px;
  overflow-y: auto;
  user-select: text;
}
.tool-card {
  border: 1px solid var(--border-soft);
  border-radius: var(--radius-sm);
  padding: 6px 10px;
  font-size: 0.75rem;
  background: var(--bg-card-soft);
}
.tc-head {
  display: flex;
  align-items: center;
  gap: 7px;
  cursor: pointer;
  min-width: 0;
}
.tc-dot {
  width: 8px;
  height: 8px;
  border-radius: 50%;
  flex: none;
  background: var(--text-3);
}
.tool-card.lv-read .tc-dot {
  background: var(--c-green);
}
.tool-card.lv-write .tc-dot {
  background: var(--c-yellow);
}
.tool-card.lv-danger .tc-dot {
  background: var(--c-red);
}
/* 执行中 / 等待确认：点用状态色 + 脉冲，不按等级显色——静止的红点像「停了 / 出错了」（2026-12-31 反馈）；
   完成后才回到等级色，回顾时一眼看出当时跑的是什么级别的操作 */
.tool-card.running .tc-dot {
  background: var(--brand-500);
  animation: tc-pulse 1.1s ease-in-out infinite;
}
.tool-card.running .tc-status {
  color: var(--brand-500);
}
.tool-card.awaiting .tc-dot {
  background: var(--c-yellow);
  animation: tc-pulse 1.1s ease-in-out infinite;
}
@keyframes tc-pulse {
  0%,
  100% {
    opacity: 1;
    transform: scale(1);
  }
  50% {
    opacity: 0.35;
    transform: scale(0.7);
  }
}
.tc-name {
  font-weight: 600;
  color: var(--text-1);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.tc-status {
  margin-left: auto;
  flex: none;
  font-size: 0.6875rem;
  color: var(--text-3);
}
.tc-status.ok {
  color: var(--c-green-ink);
}
.tc-status.error,
.tc-status.denied {
  color: var(--c-red-ink);
}
.tc-status.awaiting {
  color: var(--c-yellow-ink);
  font-weight: 600;
}
.tc-summary {
  margin-top: 3px;
  color: var(--text-2);
  word-break: break-word;
}
.tc-detail {
  margin-top: 5px;
  padding: 6px 8px;
  border-radius: var(--radius-sm);
  background: var(--bg-card-soft);
  white-space: pre-wrap;
  word-break: break-word;
  max-height: 220px;
  overflow-y: auto;
  color: var(--text-2);
  font-size: 0.71875rem;
}
.tc-more {
  display: block;
  margin-top: 4px;
  padding: 0;
  border: none;
  background: none;
  color: var(--brand-500);
  font-size: 0.6875rem;
  font-family: inherit;
  cursor: pointer;
}
.tc-more:hover {
  text-decoration: underline;
}
/* 附件（ADR 0018）：左侧圆形「＋」按钮 */
.cp-attach {
  flex: none;
  width: 28px;
  height: 28px;
  border-radius: 50%;
  border: 1px solid var(--border-soft);
  background: var(--bg-card-soft);
  color: var(--text-2);
}
.cp-attach:hover {
  background: var(--brand-50);
  color: var(--brand-500);
  border-color: color-mix(in srgb, var(--brand-500) 35%, transparent);
}
.attach-chips {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  margin-bottom: 6px;
}
.attach-chip {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  max-width: 220px;
  padding: 3px 6px 3px 4px;
  border: 1px solid var(--border-soft);
  border-radius: var(--radius-sm);
  background: var(--bg-card-soft);
  color: var(--text-2);
  font-size: 0.6875rem;
}
.attach-chip.busy {
  color: var(--text-3);
}
.attach-thumb {
  width: 28px;
  height: 28px;
  flex: none;
  object-fit: cover;
  border-radius: 4px;
}
.attach-name {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.attach-size {
  flex: none;
  color: var(--text-4);
}
.attach-x {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 18px;
  height: 18px;
  flex: none;
  border: none;
  border-radius: 50%;
  background: transparent;
  color: var(--text-3);
  cursor: pointer;
  padding: 0;
}
.attach-x:hover {
  background: var(--c-red-soft);
  color: var(--c-red-ink);
}
.bubble-atts {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  margin-bottom: 6px;
}
.bubble-att-img {
  max-width: 160px;
  max-height: 120px;
  border-radius: var(--radius-sm);
  cursor: zoom-in;
  display: block;
}
.bubble-att-file {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 2px 8px;
  border-radius: var(--radius-sm);
  background: var(--bg-card-soft);
  font-size: 0.6875rem;
  color: var(--text-2);
}
.bubble-att-file i {
  color: var(--text-4);
  font-style: normal;
}
.cp-full-image {
  display: block;
  max-width: 100%;
  max-height: 85vh;
  object-fit: contain;
  margin: 0 auto;
}
/* 「查看全文」弹层：瞬态表面（允许 backdrop-filter，约定 19），口径同对话面板其它弹层 */
.cp-full-mask {
  position: fixed;
  inset: 0;
  z-index: 340;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 24px;
  background: var(--scrim);
  -webkit-backdrop-filter: blur(6px);
  backdrop-filter: blur(6px);
}
.cp-full {
  display: flex;
  flex-direction: column;
  width: min(920px, 100%);
  max-height: 85vh;
  background: var(--bg-card);
  border: 1px solid var(--border-soft);
  border-radius: var(--radius-lg);
  box-shadow: var(--shadow-dock);
  overflow: hidden;
}
.cp-full-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  flex: none;
  padding: 8px 10px 8px 14px;
  border-bottom: 1px solid var(--border-soft);
}
.cp-full-title {
  font-size: 0.8125rem;
  font-weight: 600;
  color: var(--text-1);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.cp-full-body {
  flex: 1;
  min-height: 0;
  margin: 0;
  padding: 12px 16px;
  overflow: auto;
  font-family: var(--font-mono, ui-monospace, Consolas, monospace);
  font-size: 0.75rem;
  line-height: 1.55;
  white-space: pre-wrap;
  word-break: break-word;
  color: var(--text-2);
  user-select: text;
}
.tc-actions {
  margin-top: 7px;
  display: flex;
  gap: 8px;
}
.tc-btn {
  font-size: 0.71875rem;
  font-weight: 600;
  padding: 4px 12px;
  border-radius: var(--radius-sm);
  border: 1px solid var(--border-soft);
  background: transparent;
  color: var(--text-1);
  cursor: pointer;
}
.tc-btn:hover {
  background: var(--bg-card-soft);
}
.tc-btn.ok {
  color: var(--c-green-ink);
  border-color: var(--c-green-ink);
}
.tc-btn.always {
  color: var(--c-yellow-ink);
  border-color: var(--c-yellow-ink);
}
.tc-btn.no {
  color: var(--c-red-ink);
  border-color: var(--c-red-ink);
}
.perm-app-select {
  flex: none;
  font-size: 0.71875rem;
}

/* ---- 知识库问答：输入区开关/范围、状态行、引用 chip 与来源卡 ---- */
.cp-input-bar {
  flex-wrap: wrap;
  row-gap: 6px;
}
.cp-kb-ctl {
  flex: 0 1 auto;
  min-width: 0;
  max-width: 100%;
  height: 28px;
  display: inline-flex;
  align-items: center;
  gap: 2px;
  padding: 0;
  border: none;
  border-radius: var(--radius-sm);
  background: transparent;
}
.cp-kb-ctl.on {
  border-color: transparent;
  background: transparent;
}
.cp-kb-toggle {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  height: 24px;
  border: none;
  background: transparent;
  color: var(--text-2);
  font-size: 0.72rem;
  padding: 0 6px;
  border-radius: 5px;
  cursor: pointer;
  white-space: nowrap;
}
.cp-kb-toggle:hover:not(:disabled) {
  background: var(--bg-card-soft);
  color: var(--text-1);
}
.cp-kb-toggle.on {
  color: var(--brand-600);
  font-weight: 600;
}
.cp-kb-toggle:disabled {
  opacity: 0.45;
  cursor: default;
}
.cp-kb-ctl :deep(.cp-kb-scope) {
  width: 118px;
  height: 24px;
  min-height: 24px;
  padding: 0 6px;
  border: none;
  background: transparent;
  font-size: 0.72rem;
  flex: none;
}
.cp-kb-ctl :deep(.cp-kb-scope:hover) {
  background: var(--bg-card-soft);
}
.cp-kb-status {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 5px 7px;
  margin-top: -2px;
  padding: 0 2px;
  font-size: 0.7rem;
  line-height: 1.5;
  color: var(--brand-600);
}
.cp-kb-mode {
  display: inline-flex;
  align-items: center;
  height: 18px;
  padding: 0 6px;
  border-radius: 999px;
  background: var(--bg-card-soft);
  color: var(--text-3);
  font-size: 0.64rem;
}
.cp-kb-mode.hybrid {
  background: var(--brand-50);
  color: var(--brand-600);
  font-weight: 600;
}
.kb-answer-extra {
  margin-top: 6px;
  display: flex;
  flex-direction: column;
  gap: 7px;
  min-width: 0;
}
.kb-turn-stats {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 4px 8px;
  font-size: 0.69rem;
  line-height: 1.5;
  color: var(--text-3);
}
.kb-turn-stats > svg {
  flex: none;
  color: var(--brand-500);
}
.kb-sources {
  display: flex;
  flex-direction: column;
  gap: 5px;
  width: 100%;
  min-width: 0;
}
.kb-sources-title {
  font-size: 0.69rem;
  color: var(--text-3);
  font-weight: 600;
}
.kb-source-card {
  width: 100%;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 2px;
  padding: 7px 9px;
  border: 1px solid var(--border-soft);
  border-radius: 8px;
  background: var(--bg-card-soft);
  color: inherit;
  text-align: left;
  cursor: pointer;
}
.kb-source-card:hover {
  border-color: var(--brand-500);
  background: color-mix(in srgb, var(--brand-50) 45%, var(--bg-card-soft));
}
.kb-src-top {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
}
.kb-src-id {
  flex: none;
  font-size: 0.64rem;
  font-weight: 700;
  color: var(--brand-600);
  font-variant-numeric: tabular-nums;
}
.kb-src-title {
  flex: 1;
  min-width: 0;
  font-size: 0.72rem;
  font-weight: 600;
  color: var(--text-1);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.kb-src-meta {
  font-size: 0.67rem;
  color: var(--text-3);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.kb-src-excerpt {
  font-size: 0.69rem;
  line-height: 1.55;
  color: var(--text-2);
  display: -webkit-box;
  -webkit-line-clamp: 2;
  -webkit-box-orient: vertical;
  overflow: hidden;
}
.bubble.md :deep(.kb-cite) {
  display: inline;
  margin: 0 1px;
  padding: 1px 5px;
  border: 1px solid var(--brand-glow);
  border-radius: 5px;
  background: var(--brand-50);
  color: var(--brand-600);
  font-family: inherit;
  font-size: 0.7em;
  line-height: 1.5;
  cursor: pointer;
  vertical-align: baseline;
  overflow-wrap: anywhere;
}
.bubble.md :deep(.kb-cite:hover) {
  background: var(--brand-glow);
  text-decoration: underline;
}
</style>
