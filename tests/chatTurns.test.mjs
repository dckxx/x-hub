/**
 * AI 对话按回合分组与产物聚合（src/utils/chatTurns.ts）单测。
 * node --test tests/chatTurns.test.mjs
 */
import test from 'node:test'
import assert from 'node:assert/strict'
import {
  aggregateFileChanges,
  artifactsTitle,
  artifactsTotals,
  fileChangeOf,
  formatClock,
  formatElapsed,
  groupTurns,
  restoreCards,
  turnStatusText,
} from '../src/utils/chatTurns.ts'

/** 后端 `repo::now()` 落盘格式：UTC 无时区标记 */
function fmt(ms) {
  return new Date(ms).toISOString().replace('T', ' ').replace('Z', '') + '000'
}

const T0 = Date.UTC(2026, 11, 31, 11, 0, 0) // 19:00 本地（东八区）

function msg(id, role, content, extra = {}) {
  return { id, session_id: 1, role, content, created_at: fmt(T0 + id * 1000), ...extra }
}

const fc = (path, kind, added, removed, extra = {}) => ({
  path,
  abs: `C:\\w\\${path}`,
  kind,
  added,
  removed,
  ...extra,
})

test('按 user 消息切回合：tool_calls 叙述进 steps、tool 行进 tools、纯文本 assistant 为 reply', () => {
  const msgs = [
    msg(1, 'user', '改一下', { turn_id: 't1' }),
    msg(2, 'assistant', '我先看看', { turn_id: 't1', tool_calls: '[{"id":"c1"}]' }),
    msg(3, 'tool', '已修改 a.rs', { turn_id: 't1', tool_name: 'edit_file', tool_status: 'ok', tool_call_id: 'c1', meta: JSON.stringify(fc('a.rs', 'modified', 2, 1)) }),
    msg(4, 'assistant', '改好了', { turn_id: 't1' }),
    msg(5, 'user', '谢谢', { turn_id: 't2' }),
    msg(6, 'assistant', '不客气', { turn_id: 't2' }),
  ]
  const groups = groupTurns(msgs, '', {}, T0 + 100_000)
  assert.equal(groups.length, 2)
  const [g1, g2] = groups
  assert.equal(g1.key, 't1')
  assert.equal(g1.steps.length, 1)
  assert.equal(g1.tools.length, 1)
  assert.equal(g1.reply.id, 4)
  assert.equal(g1.status, 'done')
  assert.equal(g1.hasProcess, true)
  assert.equal(g1.fileChanges.length, 1)
  // 耗时 = user → 最终回复（3 秒）
  assert.equal(g1.elapsedMs, 3000)
  assert.ok(g1.finishedAt > 0)
  // 纯问答：没有过程，不显示状态行
  assert.equal(g2.hasProcess, false)
  assert.equal(g2.reply.id, 6)
})

test('无 turn_id 的老数据按 user 消息分组；开头孤儿回复归入无 user 的组', () => {
  const msgs = [
    msg(1, 'assistant', '我是孤儿'),
    msg(2, 'user', '你好'),
    msg(3, 'assistant', '你好！'),
  ]
  const groups = groupTurns(msgs, '', {}, T0)
  assert.equal(groups.length, 2)
  assert.equal(groups[0].user, null)
  assert.equal(groups[0].key, 'msg_1')
  assert.equal(groups[0].reply.id, 1)
  assert.equal(groups[1].key, 'msg_2')
  assert.equal(groups[1].user.id, 2)
})

test('历史回合只有过程没有回复 → stopped；live 回合按 turnMeta 取状态', () => {
  const tid = 'turn_live'
  const msgs = [
    msg(1, 'user', '跑任务', { turn_id: tid }),
    msg(2, 'assistant', '开始', { turn_id: tid, tool_calls: '[{"id":"c1"}]' }),
  ]
  const stopped = groupTurns(msgs, '', {}, T0 + 50_000)
  assert.equal(stopped[0].status, 'stopped')
  assert.equal(stopped[0].finishedAt, 0)
  // live 且无 meta：running，耗时 = now − user 时刻
  const running = groupTurns(msgs, tid, {}, T0 + 45_000)
  assert.equal(running[0].isLive, true)
  assert.equal(running[0].status, 'running')
  assert.equal(running[0].elapsedMs, 44_000)
  // live 且 meta 说已停止：以 meta 为准，fileChanges 来自 meta（库里的 tool 行还没落）
  const meta = { [tid]: { status: 'stopped', elapsedMs: 12_000, fileChanges: [fc('x.rs', 'created', 5, 0)] } }
  const done = groupTurns(msgs, tid, meta, T0 + 90_000)
  assert.equal(done[0].status, 'stopped')
  assert.equal(done[0].elapsedMs, 12_000)
  assert.equal(done[0].fileChanges.length, 1)
  assert.equal(done[0].hasProcess, true)
})

test('刚发送的 user 消息还没有 turn_id：TurnStart 到达后最后一组仍按 live 匹配（流式有地方渲染）', () => {
  // 前端构造的 userMsg 没有 turn_id；库里的消息都有
  const msgs = [
    msg(1, 'user', '上一问', { turn_id: 't_prev' }),
    msg(2, 'assistant', '上一答', { turn_id: 't_prev' }),
    msg(3, 'user', '这一问'),
  ]
  // TurnStart 之前 liveTurnId 为空：由组件兜底，这里不标记
  const before = groupTurns(msgs, '', {}, T0)
  assert.equal(before[1].isLive, false)
  // TurnStart 到达：最后一组虽然 turnId 为空，也要是 live
  const after = groupTurns(msgs, 'turn_new', {}, T0)
  assert.equal(after[1].isLive, true)
  assert.equal(after[1].status, 'running')
  // 回合结束：settleTurn 写的是后端 turnId，组自己的 turnId 还是空——状态必须按 liveTurnId 查到
  const settled = groupTurns(msgs, 'turn_new', { turn_new: { status: 'done', elapsedMs: 24_000, fileChanges: [] } }, T0)
  assert.equal(settled[1].status, 'done', '刚发送的回合结束后不能卡在执行中')
  assert.equal(settled[1].elapsedMs, 24_000)
  // 下一回合发出后（liveTurnId 换人）：上一组按历史渲染，用时仍沿用后端记录值而不是消息时间差
  const doneMsgs = [...msgs, msg(4, 'assistant', '答', { turn_id: 'turn_new' })]
  const meta = { turn_new: { status: 'done', elapsedMs: 24_000, fileChanges: [] } }
  // 常态：TurnStart 已把 turn_id 回填进 user 消息
  const filled = doneMsgs.map((m) => (m.id === 3 ? { ...m, turn_id: 'turn_new' } : m))
  const hist = groupTurns([...filled, msg(5, 'user', '再问', { turn_id: 'turn_next' })], 'turn_next', meta, T0)
  const h = hist.find((x) => x.key === 'turn_new')
  assert.equal(h.isLive, false)
  assert.equal(h.elapsedMs, 24_000)
  // 极端：user 消息没回填到（切走后 TurnStart 被丢弃）——用最终回复自带的 turn_id 查到同一个值
  const hist2 = groupTurns([...doneMsgs, msg(5, 'user', '再问', { turn_id: 'turn_next' })], 'turn_next', meta, T0)
  assert.equal(hist2.find((x) => x.key === 'msg_3').elapsedMs, 24_000)
  // 用户点了停止、保留了半截回复：下一回合发出后仍显示「已停止」，不能因为有回复就变成「已完成」
  const stoppedMsgs = [...msgs, msg(4, 'assistant', '半截', { turn_id: 'turn_new' }), msg(5, 'user', '再问', { turn_id: 'turn_next' })]
  const stoppedHist = groupTurns(stoppedMsgs, 'turn_next', { turn_new: { status: 'stopped', elapsedMs: 3000, fileChanges: [] } }, T0)
  assert.equal(stoppedHist.find((x) => x.key === 'msg_3').status, 'stopped')
  // 不是最后一组的无 turn_id 消息不沾光
  const orphan = groupTurns([msg(1, 'user', '老数据'), msg(2, 'user', '这一问', { turn_id: 'turn_new' })], 'turn_other', {}, T0)
  assert.equal(orphan[0].isLive, false)
  assert.equal(orphan[1].isLive, false)
})

test('聚合：同文件累加增删、类型按最终状态合并；坏 meta 忽略', () => {
  const out = aggregateFileChanges([
    fc('a.rs', 'created', 10, 0),
    fc('a.rs', 'modified', 2, 1),
    fc('b.rs', 'modified', 1, 1),
    fc('b.rs', 'deleted', 0, 20),
    fc('d.rs', 'moved', 0, 0, { from: 'c.rs' }),
  ])
  assert.equal(out.length, 3)
  assert.deepEqual([out[0].kind, out[0].added, out[0].removed], ['created', 12, 1])
  assert.deepEqual([out[1].kind, out[1].added, out[1].removed], ['deleted', 1, 21])
  assert.equal(out[2].from, 'c.rs')
  // 坏 JSON / 缺字段 → null，不进聚合
  assert.equal(fileChangeOf(msg(1, 'tool', 'x', { meta: '{not json' })), null)
  assert.equal(fileChangeOf(msg(2, 'tool', 'x', { meta: '{"path":1}' })), null)
  assert.equal(fileChangeOf(msg(3, 'tool', 'x')), null)
})

test('聚合：先 edit 再 rename 同一文件不拆成两条，路径跟随到新位置（与后端 record_file_change 同口径）', () => {
  const out = aggregateFileChanges([
    fc('e.rs', 'modified', 7, 2),
    fc('f.rs', 'moved', 0, 0, { from: 'e.rs', fromAbs: 'C:\\w\\e.rs' }),
  ])
  assert.equal(out.length, 1, '同一个文件只保留一条')
  assert.deepEqual([out[0].kind, out[0].path, out[0].from, out[0].added, out[0].removed], ['moved', 'f.rs', 'e.rs', 7, 2])
  // 移动之后再 edit 新路径：按 abs 直接命中
  const out2 = aggregateFileChanges([...out, fc('f.rs', 'modified', 1, 0)])
  assert.equal(out2.length, 1)
  assert.equal(out2[0].added, 8)
  // 再移一次仍合并进同一条，from 保留最初的
  const out3 = aggregateFileChanges([...out, fc('g.rs', 'moved', 0, 0, { from: 'f.rs', fromAbs: 'C:\\w\\f.rs' })])
  assert.equal(out3.length, 1)
  assert.deepEqual([out3[0].path, out3[0].from], ['g.rs', 'e.rs'])
  // 不同文件（fromAbs 对不上任何条目）照常新建
  const out4 = aggregateFileChanges([fc('x.rs', 'moved', 0, 0, { from: 'y.rs', fromAbs: 'C:\\w\\y.rs' })])
  assert.equal(out4.length, 1)
})

test('卡片还原：ok / error / cancelled→denied，缺 call_id 用消息 id 兜底', () => {
  const cards = restoreCards([
    msg(1, 'tool', '结果全文', { tool_name: 'read_file', tool_status: 'ok', tool_call_id: 'c1' }),
    msg(2, 'tool', '失败原因', { tool_name: 'bash', tool_status: 'error' }),
    msg(3, 'tool', '', { tool_name: 'x', tool_status: 'cancelled' }),
  ])
  assert.deepEqual(cards.map((c) => c.status), ['ok', 'error', 'denied'])
  assert.equal(cards[0].callId, 'c1')
  assert.equal(cards[1].callId, 'restored_2')
  assert.equal(cards[1].name, 'bash')
})

test('文案：用时 / 时刻 / 状态行 / 产物标题与合计', () => {
  assert.equal(formatElapsed(0), '0秒')
  assert.equal(formatElapsed(12_000), '12秒')
  assert.equal(formatElapsed(45 * 60_000 + 36_000), '45分36秒')
  assert.equal(formatElapsed(120_000), '2分')
  assert.equal(formatElapsed(3_600_000), '1小时')
  assert.equal(formatElapsed(3_720_000), '1小时2分')
  const local = new Date(2026, 11, 31, 19, 27)
  assert.equal(formatClock(local.getTime()), '19:27')
  assert.equal(formatClock(0), '')
  assert.equal(turnStatusText({ status: 'running', elapsedMs: 5000, finishedAt: 0 }), '执行中 · 已用时 5秒')
  assert.equal(turnStatusText({ status: 'done', elapsedMs: 45 * 60_000 + 36_000, finishedAt: local.getTime() }), '已完成，用时 45分36秒 · 19:27')
  assert.equal(turnStatusText({ status: 'stopped', elapsedMs: 1000, finishedAt: 0 }), '已停止，用时 1秒')
  assert.equal(turnStatusText({ status: 'error', elapsedMs: 1000, finishedAt: local.getTime() }), '出错了，用时 1秒 · 19:27')
  assert.equal(artifactsTitle([fc('a', 'modified', 1, 1), fc('b', 'modified', 1, 0)]), '已编辑 2 个文件')
  assert.equal(artifactsTitle([fc('a', 'created', 1, 0)]), '已创建 1 个文件')
  assert.equal(artifactsTitle([fc('a', 'deleted', 0, 1)]), '已删除 1 个文件')
  assert.equal(artifactsTitle([fc('a', 'moved', 0, 0)]), '已移动 1 个文件')
  assert.equal(artifactsTitle([fc('a', 'created', 1, 0), fc('b', 'modified', 1, 1)]), '已改动 2 个文件')
  assert.deepEqual(artifactsTotals([fc('a', 'modified', 2, 0), fc('b', 'modified', 5, 0), fc('c', 'modified', 94, 6)]), [101, 6])
})
