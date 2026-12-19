/**
 * 工作台「最近使用」卡片排序口径（src/utils/recentOrder.ts）单测。
 * 直接以 node:test + 原生类型剥离加载 TS 源码（零运行时依赖）：
 *   node --test tests/recentOrder.test.mjs
 */
import test from 'node:test'
import assert from 'node:assert/strict'
import { buildRecentManualOrder, sortRecent } from '../src/utils/recentOrder.ts'

const T0 = Date.UTC(2026, 11, 16, 8, 0, 0)

/** epoch → 后端 `repo::now()` 的落盘格式：UTC 但**无时区标记**（`YYYY-MM-DD HH:MM:SS.ffffff`） */
function fmt(ms) {
  return new Date(ms).toISOString().replace('T', ' ').replace('Z', '') + '000'
}

/**
 * 最小资源夹具：id + 启动时刻（分钟偏移，越大越新）。
 * last_launched_at 刻意用后端真实格式：此前夹具用 toISOString()（带 Z），V8 能正确解析，
 * 掩盖了「new Date() 把无时区串按本地时间解析、与 Date.now() 的 manualAt 差一个时区」的 bug
 * （2026-12-17 修：6 个用例全绿却没锁住）。manualAt 与前端一致，用真实 epoch。
 */
function res(id, minutes) {
  return { id, last_launched_at: fmt(T0 + minutes * 60_000) }
}

function ids(list) {
  return list.map((r) => r.id)
}

test('未拖过：按启动时间倒序，无启动记录的不出现', () => {
  const resources = [res(1, 10), res(2, 30), res(3, 20), { id: 4, last_launched_at: null }]
  assert.deepEqual(ids(sortRecent(resources, [], 0)), [2, 3, 1])
})

test('拖过：手动序固定不动，再启动也不重排', () => {
  // 手动把 1 排到 3 前面；此后 3 又被启动（更新）——仍按手动序
  const resources = [res(1, 10), res(2, 30), res(3, 50)]
  assert.deepEqual(ids(sortRecent(resources, [1, 3, 2], T0 + 40 * 60_000)), [1, 3, 2])
})

test('拖拽后新启动的条目插到最前，彼此按启动时间倒序；其余保持手动序', () => {
  const manualAt = T0 + 40 * 60_000
  // 4、5 是拖拽后才启动的（5 更新）；1/2/3 在手动序里
  const resources = [res(1, 10), res(2, 30), res(3, 20), res(4, 45), res(5, 50)]
  assert.deepEqual(ids(sortRecent(resources, [1, 2, 3], manualAt)), [5, 4, 1, 2, 3])
})

test('拖拽时就不可见的旧条目排在手动序之后，不冒充「新启动」', () => {
  const manualAt = T0 + 40 * 60_000
  // 9 启动于拖拽之前（比可见的都旧），不在手动序里
  const resources = [res(1, 10), res(2, 30), res(3, 20), res(9, 5)]
  assert.deepEqual(ids(sortRecent(resources, [1, 2, 3], manualAt)), [1, 2, 3, 9])
})

test('手动序里已删除 / 从未启动的 id 自动跳过；重复 id 只认首次位置', () => {
  const resources = [res(1, 10), res(2, 30)]
  assert.deepEqual(ids(sortRecent(resources, [7, 1, 2, 1], 0)), [1, 2])
})

test('拖拽落盘：可见项新顺序在前，此前固定但本次不可见的保留在后，已删除的清掉', () => {
  const alive = new Set([1, 2, 3, 4])
  // 之前固定 [1,2,3,8]；本次可见 [3,1,4]（2 被挤出视野，8 已删除）
  assert.deepEqual(buildRecentManualOrder([3, 1, 4], [1, 2, 3, 8], alive), [3, 1, 4, 2])
})

test('时区回归：后端 UTC 串与前端 Date.now() 混用，新启动判定不随机器时区漂移', () => {
  // 强制两个方向的时区，让用例与机器时区无关（UTC 机器上旧实现恰好也能通过，区分不出来）：
  // 后端串被当本地时间解析——东八区早 8h（新启动被判成旧条目）、美东晚 5h（旧条目冒充新启动）
  const prevTz = process.env.TZ
  try {
    for (const tz of ['Asia/Shanghai', 'America/New_York']) {
      process.env.TZ = tz
      const manualAt = Date.UTC(2026, 11, 16, 2, 0, 0) // 拖拽时刻 02:00 UTC
      const resources = [
        { id: 1, last_launched_at: fmt(Date.UTC(2026, 11, 16, 1, 0, 0)) }, // 在手动序里，固定不动
        { id: 2, last_launched_at: fmt(Date.UTC(2026, 11, 16, 2, 30, 0)) }, // 拖拽后 30min 启动 → 新启动，插最前
        { id: 3, last_launched_at: fmt(Date.UTC(2026, 11, 16, 0, 30, 0)) }, // 拖拽前启动、不在手动序 → 旧条目，排最后
      ]
      assert.deepEqual(ids(sortRecent(resources, [1], manualAt)), [2, 1, 3], tz)
    }
  } finally {
    if (prevTz === undefined) delete process.env.TZ
    else process.env.TZ = prevTz
  }
})
