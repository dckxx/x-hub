/**
 * 速达视图缩放口径（src/utils/sudaIconScale.ts）单测。
 * 直接以 node:test + 原生类型剥离加载 TS 源码（零运行时依赖）：
 *   node --test tests/sudaIconScale.test.mjs
 */
import test from 'node:test'
import assert from 'node:assert/strict'
import {
  autoSudaScale,
  effectiveSudaScale,
  normalizeSudaScale,
  SUDA_AUTO_BASE_WIDTH,
  SUDA_AUTO_MAX,
  SUDA_AUTO_MIN,
} from '../src/utils/sudaIconScale.ts'

test('autoSudaScale：基准宽度 = 1，越宽越大、越窄越小', () => {
  assert.equal(autoSudaScale(SUDA_AUTO_BASE_WIDTH), 1)
  assert.ok(autoSudaScale(1500) > 1)
  assert.ok(autoSudaScale(1000) < 1)
})

test('autoSudaScale：非法/非正宽度回退 1，倍率钳在 0.75–1.6', () => {
  assert.equal(autoSudaScale(0), 1)
  assert.equal(autoSudaScale(NaN), 1)
  assert.equal(autoSudaScale(-100), 1)
  assert.equal(autoSudaScale(500), SUDA_AUTO_MIN)
  assert.equal(autoSudaScale(5000), SUDA_AUTO_MAX)
})

test('effectiveSudaScale：手动档位 × 自适应倍率，钳到 0.5–2.0', () => {
  assert.equal(effectiveSudaScale(1, 1), 1)
  assert.ok(Math.abs(effectiveSudaScale(0.8, 1.25) - 1) < 1e-9)
  assert.equal(effectiveSudaScale(1.4, 1.6), 2) // 2.24 → 钳到 2
  assert.equal(effectiveSudaScale(null, 1.25), 1.25) // null = 标准档 1
  assert.equal(effectiveSudaScale(1, 0.75), 0.75)
  assert.equal(effectiveSudaScale(0.5, 0.75), 0.5) // 0.375 → 钳到 0.5
  assert.equal(effectiveSudaScale(1, 0), 1) // 非法自适应倍率按 1
})

test('normalizeSudaScale：非法值回退 1，范围 0.5–2', () => {
  assert.equal(normalizeSudaScale(undefined), 1)
  assert.equal(normalizeSudaScale(NaN), 1)
  assert.equal(normalizeSudaScale(3), 2)
  assert.equal(normalizeSudaScale(0.1), 0.5)
  assert.equal(normalizeSudaScale(1.2), 1.2)
})
