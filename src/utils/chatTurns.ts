/**
 * AI 对话按回合（turn）分组（2026-12-31，对齐 DSH 的回合展示）。
 *
 * 一次用户输入 = 一个回合块：
 *   [用户消息] → [状态行：已完成，用时 N · 时刻 ˅] → [执行过程（默认折叠）：任务 / 叙述 / 工具卡片]
 *   → [最终回复] → [产物卡片：已编辑 N 个文件 +a -b]
 * 工具过程不再平铺在回复下方，全部收进可折叠的执行过程里；重开会话时从落库的 tool 消息还原。
 *
 * 纯函数、零运行时依赖（类型导入剥离后消失），ChatPanel 的 computed 与单测共用一份口径。
 */
import type { ChatMessage, FileChange } from '../api/tauri.ts'
import { parseTimestamp } from './time.ts'

export type TurnStatus = 'running' | 'done' | 'stopped' | 'error'

/** 当前会话内实时回合的元信息（内存态；后端 TurnDone / 前端收尾时写入） */
export interface TurnMeta {
  status: TurnStatus
  elapsedMs: number
  fileChanges: FileChange[]
}

/** 从落库 tool 消息还原的工具卡片（只读态，可展开看结果全文） */
export interface RestoredCard {
  callId: string
  name: string
  summary: string
  detail: string
  status: 'ok' | 'error' | 'denied'
}

export interface TurnGroup {
  /** 渲染 key：turn_id；无 turn_id 的老数据按首条消息 id */
  key: string
  turnId: string | null
  /** 进行中的回合（本会话实时；过程由 turnFlow 承载，不从消息还原） */
  isLive: boolean
  user: ChatMessage | null
  /** 带 tool_calls 的 assistant 叙述（按发生顺序） */
  steps: ChatMessage[]
  /** tool 结果消息 */
  tools: ChatMessage[]
  /** 最终回复：最后一条不带 tool_calls 的 assistant 消息 */
  reply: ChatMessage | null
  /** 状态行只在发生过工具调用 / 有文件改动时出现——纯问答保持简洁 */
  hasProcess: boolean
  status: TurnStatus
  elapsedMs: number
  /** 完成时刻（epoch 毫秒；未完成为 0） */
  finishedAt: number
  fileChanges: FileChange[]
}

/** 解析一条消息 meta 里的 FileChange（坏 JSON / 非 tool 消息 → null） */
export function fileChangeOf(m: ChatMessage): FileChange | null {
  const raw = (m.meta ?? '').trim()
  if (!raw) return null
  try {
    const v = JSON.parse(raw)
    if (!v || typeof v !== 'object' || typeof v.path !== 'string' || typeof v.abs !== 'string') return null
    return v as FileChange
  } catch {
    return null
  }
}

function mergeKind(prev: FileChange['kind'], next: FileChange['kind']): FileChange['kind'] {
  // 与后端 TurnArtifacts::record_file_change 同口径：删除优先（文件最终不在）、新建优先于改/移、移动优先于改
  if (next === 'deleted') return 'deleted'
  if (next === 'created' || prev === 'created') return 'created'
  if (prev === 'moved' || next === 'moved') return 'moved'
  return 'modified'
}

/** 按文件（abs）聚合改动：增删行数累加、类型按最终状态合并 */
export function aggregateFileChanges(changes: FileChange[]): FileChange[] {
  const out: FileChange[] = []
  for (const fc of changes) {
    // 先按当前路径找；找不到再按移动前的路径找——与后端 record_file_change 同口径，
    // 「先 edit 再 rename」不拆成两条，命中后路径跟随到新位置
    const prev = out.find((c) => c.abs === fc.abs) ?? (fc.fromAbs ? out.find((c) => c.abs === fc.fromAbs) : undefined)
    if (!prev) {
      out.push({ ...fc })
      continue
    }
    prev.added += fc.added
    prev.removed += fc.removed
    prev.kind = mergeKind(prev.kind, fc.kind)
    if (prev.from === undefined) prev.from = fc.from
    prev.abs = fc.abs
    prev.path = fc.path
  }
  return out
}

/** 把消息列表切成回合组（见文件头）。liveTurnId = 本会话进行中 / 刚完成回合的 turn_id；turnMeta 是其运行时元信息 */
export function groupTurns(
  messages: ChatMessage[],
  liveTurnId: string,
  turnMeta: Record<string, TurnMeta>,
  nowMs: number,
): TurnGroup[] {
  const groups: TurnGroup[] = []
  let cur: TurnGroup | null = null
  const open = (turnId: string | null, user: ChatMessage | null, key: string): TurnGroup => {
    cur = { key, turnId, isLive: false, user, steps: [], tools: [], reply: null, hasProcess: false, status: 'done', elapsedMs: 0, finishedAt: 0, fileChanges: [] }
    groups.push(cur)
    return cur
  }
  for (const m of messages) {
    if (m.role === 'user') {
      open(m.turn_id ?? null, m, m.turn_id || `msg_${m.id}`)
      continue
    }
    // 开头没有 user 的孤儿回复（老数据 / 中途删除）：归入一个无 user 的组，turnId 取消息自己的
    const g = cur ?? open(m.turn_id ?? null, null, m.turn_id || `msg_${m.id}`)
    if (m.role === 'tool') {
      g.tools.push(m)
    } else if (m.tool_calls && m.tool_calls.trim()) {
      g.steps.push(m)
    } else {
      g.reply = m
    }
  }
  const lastIdx = groups.length - 1
  for (let i = 0; i < groups.length; i++) {
    const g = groups[i]
    const tid = g.turnId ?? ''
    // 刚发出的那条 user 消息由前端构造、还没有 turn_id（后端在 TurnStart 才生成、落库后才回读）：
    // 它所在的最后一组按「进行中」匹配——否则 TurnStart 到达后 liveTurnId 非空、组件侧的兜底失效，
    // 流式输出就没了地方渲染（2026-12-31 回归：发消息后一片空白、直到最终回复突然出现）
    const justSent = i === lastIdx && !!g.user && !g.user.turn_id
    if (tid ? tid === liveTurnId : justSent && !!liveTurnId) {
      g.isLive = true
      // 收尾状态按真实 turn_id 查（settleTurn 写的键是后端的 turnId）：刚发送的组 turnId 为空，
      // 不回退到 liveTurnId 就永远查不到「已完成」，状态行卡在「执行中」（2027-01-01 修）
      const meta = turnMeta[tid || liveTurnId]
      g.status = meta?.status ?? 'running'
      const startedAt = g.user ? parseTimestamp(g.user.created_at) : 0
      g.elapsedMs = meta?.elapsedMs ?? (startedAt ? Math.max(0, nowMs - startedAt) : 0)
      g.fileChanges = meta?.fileChanges ? aggregateFileChanges(meta.fileChanges) : []
      g.finishedAt = g.reply ? parseTimestamp(g.reply.created_at) : meta?.status && meta.status !== 'running' ? nowMs : 0
      // live 回合的过程在 turnFlow 里；hasProcess 由组件按 turnFlow 补判
      g.hasProcess = g.fileChanges.length > 0
      continue
    }
    // 历史回合：本会话内跑过的沿用记录的状态（停止时保留的半截回复是「已停止」而不是「已完成」）；
    // 重开会话后的只能推断——有最终回复 = 已完成，只有过程没有回复 = 中断 / 出错
    const metaKey = tid || g.reply?.turn_id || ''
    const meta = turnMeta[metaKey]
    g.status = meta?.status ?? (g.reply ? 'done' : g.steps.length || g.tools.length ? 'stopped' : 'done')
    const startedAt = g.user ? parseTimestamp(g.user.created_at) : 0
    g.finishedAt = g.reply ? parseTimestamp(g.reply.created_at) : 0
    // 用时：本会话内跑过的回合沿用后端记录的精确值（下次发消息后组不再 live，不能让「24秒」变「25秒」）；
    // 重开会话后的历史回合只有消息时间差可用
    g.elapsedMs = meta?.elapsedMs ?? (startedAt && g.finishedAt ? Math.max(0, g.finishedAt - startedAt) : 0)
    // 历史回合：优先用本会话收尾时记录的聚合产物（含只存在 turnMeta 里的改动），
    // 重开会话 / 跨实例后没有 turnMeta，再从落库 tool 消息的 meta 聚合
    g.fileChanges = meta?.fileChanges
      ? aggregateFileChanges(meta.fileChanges)
      : aggregateFileChanges(g.tools.map(fileChangeOf).filter((x): x is FileChange => x !== null))
    g.hasProcess = g.steps.length > 0 || g.tools.length > 0 || g.fileChanges.length > 0
  }
  return groups
}

/** 落库只存全文：卡片头下的一句话取首个非空行（截 120 字），全文在展开详情里 */
function headline(text: string): string {
  const first = text.split('\n').find((l) => l.trim())?.trim() ?? ''
  return first.length > 120 ? `${first.slice(0, 120)}…` : first
}

/** 落库 tool 消息 → 只读卡片（状态文案与实时卡片同口径；cancelled 归入 denied） */
export function restoreCards(tools: ChatMessage[]): RestoredCard[] {
  const out: RestoredCard[] = []
  for (const m of tools) {
    const status: RestoredCard['status'] =
      m.tool_status === 'ok' ? 'ok' : m.tool_status === 'error' ? 'error' : 'denied'
    out.push({
      callId: m.tool_call_id || `restored_${m.id}`,
      name: m.tool_name || 'tool',
      summary: headline(m.content),
      detail: m.content,
      status,
    })
  }
  return out
}

/** 用时文案：「12秒」「45分36秒」「1小时2分」 */
export function formatElapsed(ms: number): string {
  const total = Math.max(0, Math.round(ms / 1000))
  const h = Math.floor(total / 3600)
  const m = Math.floor((total % 3600) / 60)
  const s = total % 60
  if (h > 0) return m > 0 ? `${h}小时${m}分` : `${h}小时`
  if (m > 0) return s > 0 ? `${m}分${s}秒` : `${m}分`
  return `${s}秒`
}

/** 时刻文案 HH:mm（本地时区） */
export function formatClock(ms: number): string {
  if (!ms) return ''
  const d = new Date(ms)
  return `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`
}

/** 状态行文案 */
export function turnStatusText(g: Pick<TurnGroup, 'status' | 'elapsedMs' | 'finishedAt'>): string {
  switch (g.status) {
    case 'running':
      return `执行中 · 已用时 ${formatElapsed(g.elapsedMs)}`
    case 'stopped':
      return `已停止，用时 ${formatElapsed(g.elapsedMs)}${g.finishedAt ? ` · ${formatClock(g.finishedAt)}` : ''}`
    case 'error':
      return `出错了，用时 ${formatElapsed(g.elapsedMs)}${g.finishedAt ? ` · ${formatClock(g.finishedAt)}` : ''}`
    default:
      return `已完成，用时 ${formatElapsed(g.elapsedMs)}${g.finishedAt ? ` · ${formatClock(g.finishedAt)}` : ''}`
  }
}

/** 产物卡片标题：按改动类型取动词，混合时用「改动」 */
export function artifactsTitle(changes: FileChange[]): string {
  const n = changes.length
  const kinds = new Set(changes.map((c) => c.kind))
  let verb = '改动'
  if (kinds.size === 1) {
    const k = [...kinds][0]
    verb = k === 'created' ? '创建' : k === 'modified' ? '编辑' : k === 'deleted' ? '删除' : '移动'
  }
  return `已${verb} ${n} 个文件`
}

/** 产物卡片增删合计：[added, removed] */
export function artifactsTotals(changes: FileChange[]): [number, number] {
  return changes.reduce(([a, r], c) => [a + c.added, r + c.removed], [0, 0])
}
