/**
 * 启动密码 / 主窗锁屏的前端状态（单例，只用于主窗口）。
 *
 * - 状态由后端 `app_lock_*` 命令给（后端只给布尔值，密码/恢复码哈希不出 Rust）。
 * - `main.ts` 在显示主窗口之前 `await initAppLock()`：开了「启动时需要密码」时，
 *   锁屏层已经盖好再 show，避免先闪一下工作台内容。
 * - 「从托盘 / 最小化恢复时需要密码」由后端在主窗恢复时 emit `app-lock-requested`，
 *   主窗 App.vue 监听后调用 `requestAppLock()`。
 */
import { reactive } from 'vue'
import { isTauri, tauriApi, type AppLockStatus } from '../api/tauri'

export const appLock = reactive({
  /** 是否已从后端读到状态（主窗 show 之前会先完成） */
  ready: false,
  hasPassword: false,
  /** 启动时需要密码 */
  onStartup: false,
  /** 从托盘 / 最小化恢复时需要密码 */
  onRestore: false,
  /** 后端锁存着「尚未解锁的恢复锁屏」请求（事件丢失/显示早于事件时的兜底） */
  pendingRestoreLock: false,
  /** 当前是否显示锁屏层（只在主窗口用） */
  locked: false,
})

/** 把后端状态写进响应式对象（不碰 locked） */
export function applyAppLockStatus(status: AppLockStatus) {
  appLock.hasPassword = status.hasPassword
  appLock.onStartup = status.onStartup
  appLock.onRestore = status.onRestore
  appLock.pendingRestoreLock = status.pendingRestoreLock === true
}

/** 重新向后端拉一次状态（设置页改完密码/开关后调用） */
export async function refreshAppLockStatus(): Promise<AppLockStatus | null> {
  if (!isTauri()) return null
  const status = await tauriApi.appLockStatus()
  applyAppLockStatus(status)
  return status
}

/** 主窗启动时调用（main.ts，show 之前）：读状态并按「启动时需要密码」决定初始锁定 */
export async function initAppLock(): Promise<void> {
  if (!isTauri()) return
  try {
    await refreshAppLockStatus()
  } catch (e) {
    console.warn('[app-lock] 读取启动密码状态失败', e)
  }
  appLock.locked =
    appLock.hasPassword && (appLock.onStartup || appLock.pendingRestoreLock)
  appLock.ready = true
}

/** 监听挂载后补读一次后端锁存位：事件早于监听（或已被丢弃）时也能上锁。 */
export async function syncPendingRestoreLock(): Promise<void> {
  if (!isTauri()) return
  try {
    const status = await tauriApi.appLockStatus()
    applyAppLockStatus(status)
    if (appLock.hasPassword && appLock.pendingRestoreLock) appLock.locked = true
  } catch {
    /* 读不到按无待锁处理（启动时的 initAppLock 已有同样兜底） */
  }
}

/** 收到后端「从隐藏/最小化恢复」的锁屏请求（幂等：已锁着就保持锁着） */
export function requestAppLock() {
  if (appLock.hasPassword) appLock.locked = true
}

/** 解锁（密码校验成功后调用） */
export function unlockApp() {
  appLock.locked = false
  appLock.pendingRestoreLock = false
}
