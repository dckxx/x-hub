import type { Resource } from '../api/tauri'
// 带 .ts 扩展名：tests/recentOrder.test.mjs 经 node 原生类型剥离直接加载本文件（同 guideToc/sudaCustom）
import { parseTimestamp } from './time.ts'

/**
 * 工作台「最近使用」卡片的排序口径——真卡（RecentBar）、布局编辑器缩印（useDashPreviewData）
 * 与 store 落盘三处共用的唯一实现（约定 27 预览口径铁律：缩印顺序与真卡不符会被当成新 bug）。
 *
 * 2026-12-16 起支持手动拖拽排序，规则（与用户确认的口径）：
 * - 从未拖过（manualOrder 为空）= 按 last_launched_at 倒序，即原「最近使用」行为；
 * - 拖过 = 手动序里的条目**固定**为该顺序，再启动也不移动；
 *   不在手动序里、且启动时间晚于拖拽时刻（manualAt）的条目算「新启动」，排在**最前**、
 *   彼此按启动时间倒序——「新启动的插到最前，其余保持手动序」；
 *   不在手动序里、启动时间不晚于拖拽时刻的（拖拽时就没显示出来的旧条目）排在手动序之后，
 *   同样按启动时间倒序，不抢新启动条目的位置。
 * - 只收有启动记录（last_launched_at 非空）的资源；手动序里已删除 / 从未启动的 id 自动跳过。
 */

/**
 * 启动时刻 → epoch。必须走 `parseTimestamp`（2026-12-17 修）：后端 `repo::now()` 落盘的是
 * **无时区标记的 UTC 串**（`YYYY-MM-DD HH:MM:SS.ffffff`），`new Date()` 会按本地时区解析——东八区
 * 比真实早 8h。只做相对倒序时所有条目偏差一致、无感（原 RecentBar 就是这样）；但本文件要拿它和
 * `recent_manual_at`（`Date.now()`，真实 epoch）做**绝对比较**来区分「新启动 / 旧条目」，偏差在此
 * 暴露：拖拽后 8 小时内启动的程序被判成旧条目掉到手动序末尾，负偏移时区则相反。
 * store 乐观更新写的 `toISOString()` 带 Z，所以当场看着对、重启后从后端重载才跳位。
 */
function launchedAtMs(r: Resource): number {
  return parseTimestamp(r.last_launched_at as string)
}

function byLaunchedDesc(list: Resource[]): Resource[] {
  return [...list].sort((a, b) => launchedAtMs(b) - launchedAtMs(a))
}

/** 「最近使用」的完整有序列表（调用方按格子容量自行截取前 N 个） */
export function sortRecent(
  resources: readonly Resource[],
  manualOrder: readonly number[],
  manualAt: number,
): Resource[] {
  const candidates = resources.filter((r) => r.last_launched_at)
  if (!manualOrder.length) return byLaunchedDesc(candidates)
  const rank = new Map<number, number>()
  manualOrder.forEach((id, i) => {
    if (!rank.has(id)) rank.set(id, i)
  })
  const pinned = candidates
    .filter((r) => rank.has(r.id))
    .sort((a, b) => (rank.get(a.id) as number) - (rank.get(b.id) as number))
  const others = candidates.filter((r) => !rank.has(r.id))
  const fresh = byLaunchedDesc(others.filter((r) => launchedAtMs(r) > manualAt))
  const stale = byLaunchedDesc(others.filter((r) => launchedAtMs(r) <= manualAt))
  return [...fresh, ...pinned, ...stale]
}

/**
 * 一次拖拽落盘的手动序：当前可见项的新顺序在前；此前已固定、但本次不可见（格子变小 /
 * 已被新启动条目挤出视野）的条目追加在后，保留它们原有的相对顺序——拖一次不该把之前
 * 排好的顺序弄丢。已删除的资源（不在 aliveIds 里）顺手清掉。
 */
export function buildRecentManualOrder(
  visibleIds: readonly number[],
  prevOrder: readonly number[],
  aliveIds: ReadonlySet<number>,
): number[] {
  const visible = new Set(visibleIds)
  const kept = prevOrder.filter((id) => aliveIds.has(id) && !visible.has(id))
  return [...visibleIds, ...kept]
}
