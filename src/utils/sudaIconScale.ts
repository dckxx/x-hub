/**
 * 速达视图「图标 / 卡片」缩放口径（唯一实现）。
 *
 * 最终缩放 = 手动档位（全局 `suda_icon_scale`，分区可用 `zone.scale` 覆盖）×
 * 窗口自适应倍率。自适应倍率按速达视图内容区宽度换算：默认窗口（1400×900、
 * 侧栏收起）下 .suda 内容区约 1280px，此时倍率为 1（维持现有观感）；
 * 窗口变宽 → 图标/卡片等比变大，变窄 → 等比变小；上下限 0.75–1.6 防止极端窗口下
 * 过小或过大。手动档位仍保留为相对倍率（特小 0.6 / 小 0.8 / 标准 1 / 大 1.2 / 特大 1.4）。
 */

/** 自适应基准内容宽度：默认窗口 1400×900、侧栏收起时 .suda 内容区约 1280px */
export const SUDA_AUTO_BASE_WIDTH = 1280
/** 自适应倍率下限（极窄窗口不再继续缩） */
export const SUDA_AUTO_MIN = 0.75
/** 自适应倍率上限（超大窗口不再继续涨） */
export const SUDA_AUTO_MAX = 1.6
/** 最终缩放范围：与后端 set_zone_scale 的 0.5–2.0 校验同口径 */
export const SUDA_SCALE_MIN = 0.5
export const SUDA_SCALE_MAX = 2

/** 手动档位值规范化：非数字回退 1，范围钳到 0.5–2.0（与后端分区级校验同口径） */
export function normalizeSudaScale(value: unknown): number {
  return typeof value === 'number' && Number.isFinite(value)
    ? Math.min(SUDA_SCALE_MAX, Math.max(SUDA_SCALE_MIN, value))
    : 1
}

/** 速达视图内容区宽度 → 窗口自适应倍率（非法/非正宽度按基准 1 处理） */
export function autoSudaScale(contentWidth: number): number {
  if (!Number.isFinite(contentWidth) || contentWidth <= 0) return 1
  return Math.min(
    SUDA_AUTO_MAX,
    Math.max(SUDA_AUTO_MIN, contentWidth / SUDA_AUTO_BASE_WIDTH),
  )
}

/**
 * 生效缩放 =（分区覆盖 ?? 手动全局档位）× 自适应倍率，再钳到 0.5–2.0。
 * `manualScale` 为 null/undefined 时按标准档 1 处理。
 */
export function effectiveSudaScale(
  manualScale: number | null | undefined,
  auto: number,
): number {
  const base = manualScale == null ? 1 : normalizeSudaScale(manualScale)
  const autoScale = Number.isFinite(auto) && auto > 0 ? auto : 1
  return Math.min(SUDA_SCALE_MAX, Math.max(SUDA_SCALE_MIN, base * autoScale))
}
