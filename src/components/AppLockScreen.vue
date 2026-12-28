<script setup lang="ts">
// 启动密码锁屏层（只挂在主窗口，见 App.vue）。
//
// - 整屏虚化：fixed 铺满窗口 + backdrop-filter 模糊底层工作台 + 半透明蒙版；
//   中间一张卡片放密码输入框。
// - 三个状态：unlock（输密码）/ recover（忘记密码 → 恢复码重置）/ recovery-done
//   （重置成功后展示新恢复码，仅此一次）。
// - 锁屏期间：焦点陷阱把 Tab 限制在卡片内；卡片外的键盘事件在 window 捕获阶段拦掉，
//   防止 Ctrl+K / Esc 等主窗快捷键在未解锁时生效。
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { Lock } from '@lucide/vue'
import { isTauri, tauriApi } from '../api/tauri'
import { appLock, unlockApp } from '../composables/useAppLock'
import { useFocusTrap } from '../composables/useFocusTrap'
import PasswordInput from './PasswordInput.vue'
import RecoveryCodeBox from './RecoveryCodeBox.vue'

type LockMode = 'unlock' | 'recover' | 'recovery-done'

const overlayRef = ref<HTMLElement | null>(null)
const cardRef = ref<HTMLElement | null>(null)
const pwdInputRef = ref<{ focus: () => void } | null>(null)
const recoveryInputRef = ref<HTMLInputElement | null>(null)
const doneBtnRef = ref<HTMLButtonElement | null>(null)

const mode = ref<LockMode>('unlock')
const pwd = ref('')
const error = ref('')
const busy = ref(false)
const recCode = ref('')
const recNew = ref('')
const recConfirm = ref('')
const recError = ref('')
const recBusy = ref(false)
const newRecovery = ref('')
const shake = ref(false)
let shakeTimer: number | undefined

// 焦点陷阱：锁屏期间 Tab 只在卡片内循环；初始焦点由下面的 watch → focusPrimary() 负责
const lockVisible = computed({
  get: () => appLock.locked,
  set: () => {},
})
useFocusTrap(lockVisible, cardRef)

async function focusPrimary() {
  await nextTick()
  if (mode.value === 'unlock') pwdInputRef.value?.focus()
  else if (mode.value === 'recover') recoveryInputRef.value?.focus()
  else doneBtnRef.value?.focus()
}

function resetFields() {
  pwd.value = ''
  error.value = ''
  busy.value = false
  recCode.value = ''
  recNew.value = ''
  recConfirm.value = ''
  recError.value = ''
  recBusy.value = false
  newRecovery.value = ''
}

// 上锁：回到「输入密码」态并清空上一次的输入
watch(
  () => appLock.locked,
  (locked) => {
    if (!locked) return
    mode.value = 'unlock'
    resetFields()
    void focusPrimary()
  },
)
watch(mode, () => {
  error.value = ''
  recError.value = ''
  void focusPrimary()
})

function triggerShake() {
  shake.value = true
  window.clearTimeout(shakeTimer)
  shakeTimer = window.setTimeout(() => {
    shake.value = false
  }, 420)
}

function errText(e: unknown, fallback: string): string {
  if (typeof e === 'string' && e.trim()) return e
  if (e instanceof Error && e.message) return e.message
  return fallback
}

async function submitPassword() {
  if (busy.value || !pwd.value) return
  busy.value = true
  error.value = ''
  let ok = false
  try {
    ok = await tauriApi.appLockVerify(pwd.value)
  } catch (e) {
    error.value = errText(e, '验证失败，请重试')
  } finally {
    // 输入框在 busy 期间是 disabled —— 必须等它恢复可聚焦后再 focus()，否则焦点会丢
    busy.value = false
  }
  if (ok) {
    pwd.value = ''
    unlockApp()
    return
  }
  if (!error.value) {
    error.value = '密码不正确，请重试'
    pwd.value = ''
    triggerShake()
  }
  await focusPrimary()
}

function startRecovery() {
  mode.value = 'recover'
}

function backToUnlock() {
  mode.value = 'unlock'
}

async function submitRecovery() {
  if (recBusy.value) return
  recError.value = ''
  if (recNew.value.length < 4) {
    recError.value = '新密码至少 4 位'
    return
  }
  if (recNew.value !== recConfirm.value) {
    recError.value = '两次输入的新密码不一致'
    return
  }
  recBusy.value = true
  try {
    const res = await tauriApi.appLockResetWithRecovery(recCode.value, recNew.value)
    newRecovery.value = res.recoveryCode
    mode.value = 'recovery-done'
  } catch (e) {
    recError.value = errText(e, '重置失败，请重试')
  } finally {
    recBusy.value = false
  }
  if (recError.value) {
    // 同密码框：busy 解除后再把焦点还回去
    await nextTick()
    recoveryInputRef.value?.focus()
  }
}

function finishRecovery() {
  // 新密码已经落库并生效：确认已保存恢复码后直接解锁
  resetFields()
  unlockApp()
}

// 锁屏期间：不在卡片内的键盘事件一律拦掉（窗口捕获阶段），防止主窗快捷键穿透
function blockOutsideKeys(e: KeyboardEvent) {
  if (!appLock.locked) return
  const root = overlayRef.value
  if (root && e.target instanceof Node && root.contains(e.target)) return
  e.preventDefault()
  e.stopPropagation()
}

onMounted(() => {
  if (isTauri()) window.addEventListener('keydown', blockOutsideKeys, true)
})
onBeforeUnmount(() => {
  window.removeEventListener('keydown', blockOutsideKeys, true)
  window.clearTimeout(shakeTimer)
})
</script>

<template>
  <Teleport to="body">
    <div
      v-if="appLock.locked"
      ref="overlayRef"
      class="app-lock"
      role="dialog"
      aria-modal="true"
      aria-label="x-hub 已锁定"
      @keydown.stop
      @keyup.stop
    >
      <div ref="cardRef" class="app-lock-card" :class="{ shake }">
        <div class="app-lock-badge" aria-hidden="true">
          <Lock :size="26" :stroke-width="1.8" />
        </div>

        <template v-if="mode === 'unlock'">
          <h2 class="app-lock-title">x-hub 已锁定</h2>
          <p class="app-lock-desc">输入启动密码解锁</p>
          <form class="app-lock-form" @submit.prevent="submitPassword">
            <PasswordInput
              ref="pwdInputRef"
              v-model="pwd"
              variant="lock"
              autocomplete="off"
              placeholder="请输入密码"
              aria-label="启动密码"
              :disabled="busy"
            />
            <p v-if="error" class="app-lock-error" role="alert">{{ error }}</p>
            <button class="app-lock-btn" type="submit" :disabled="busy || !pwd">
              {{ busy ? '验证中…' : '解锁' }}
            </button>
          </form>
          <button type="button" class="app-lock-link" @click="startRecovery">
            忘记密码？用恢复码重置
          </button>
        </template>

        <template v-else-if="mode === 'recover'">
          <h2 class="app-lock-title">用恢复码重置密码</h2>
          <p class="app-lock-desc">输入设置密码时保存的恢复码，再设一个新密码</p>
          <form class="app-lock-form" @submit.prevent="submitRecovery">
            <input
              ref="recoveryInputRef"
              v-model="recCode"
              class="app-lock-input app-lock-code-input"
              type="text"
              autocomplete="off"
              spellcheck="false"
              placeholder="恢复码（XXXX-XXXX-XXXX-XXXX）"
              aria-label="恢复码"
              :disabled="recBusy"
            />
            <PasswordInput
              v-model="recNew"
              variant="lock"
              autocomplete="new-password"
              placeholder="新密码（至少 4 位）"
              aria-label="新密码"
              :disabled="recBusy"
            />
            <PasswordInput
              v-model="recConfirm"
              variant="lock"
              autocomplete="new-password"
              placeholder="再输一次新密码"
              aria-label="确认新密码"
              :disabled="recBusy"
            />
            <p v-if="recError" class="app-lock-error" role="alert">{{ recError }}</p>
            <button class="app-lock-btn" type="submit" :disabled="recBusy || !recCode || !recNew">
              {{ recBusy ? '验证中…' : '重置密码' }}
            </button>
          </form>
          <button type="button" class="app-lock-link" @click="backToUnlock">返回输入密码</button>
        </template>

        <template v-else>
          <h2 class="app-lock-title">密码已重置</h2>
          <p class="app-lock-desc">请立即保存新的恢复码——它只显示这一次，旧的恢复码已作废。</p>
          <div class="app-lock-code" aria-label="新的恢复码">
            <RecoveryCodeBox :code="newRecovery" />
          </div>
          <p class="app-lock-warn">
            点右侧小图标可一键复制（不会进剪贴板历史）。忘记密码时凭它重置；如果连恢复码也丢了，只能清除锁屏设置（数据不受影响）。
          </p>
          <button ref="doneBtnRef" class="app-lock-btn" type="button" @click="finishRecovery">
            我已保存，解锁
          </button>
        </template>
      </div>
    </div>
  </Teleport>
</template>

<style scoped>
.app-lock {
  position: fixed;
  inset: 0;
  /* 要高于所有主窗浮层（布局编辑器的形态切换浮层 z-index: 1100 等），否则它们会露在锁屏之上 */
  z-index: 10000;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 24px;
  /* 整屏虚化：底层工作台被模糊 + 一层半透明蒙版 */
  background: color-mix(in srgb, var(--bg-page) 42%, transparent);
  backdrop-filter: blur(26px) saturate(0.9);
  -webkit-backdrop-filter: blur(26px) saturate(0.9);
  animation: app-lock-fade 0.18s ease-out;
}
.app-lock-card {
  width: min(360px, calc(100vw - 48px));
  display: flex;
  flex-direction: column;
  align-items: center;
  text-align: center;
  padding: 28px 28px 22px;
  border-radius: var(--radius-lg);
  border: 1px solid var(--border-soft);
  /* 锁屏卡片用不透明面板底（浮窗面板令牌）：暗色下 --bg-card-solid 只有 20% 白，文字对比不够 */
  background: var(--bg-float-panel);
  box-shadow: var(--shadow-hover);
}
.app-lock-card.shake {
  animation: app-lock-shake 0.4s ease;
}
.app-lock-badge {
  width: 56px;
  height: 56px;
  border-radius: 16px;
  display: flex;
  align-items: center;
  justify-content: center;
  margin-bottom: 12px;
  color: var(--brand-500);
  background: var(--brand-50);
}
.app-lock-title {
  margin: 0;
  font-size: 1.0625rem;
  font-weight: 650;
  color: var(--text-1);
}
.app-lock-desc {
  margin: 6px 0 16px;
  font-size: 0.8125rem;
  line-height: 1.5;
  color: var(--text-3);
}
.app-lock-form {
  width: 100%;
  display: flex;
  flex-direction: column;
  gap: 10px;
}
.app-lock-input {
  width: 100%;
  box-sizing: border-box;
  padding: 9px 12px;
  border: 1px solid var(--border-soft);
  border-radius: var(--radius-md);
  background: var(--bg-float-input);
  color: var(--text-1);
  font-size: 0.875rem;
  outline: none;
  transition: border-color 0.15s, box-shadow 0.15s;
}
.app-lock-input::placeholder {
  color: var(--text-3);
}
.app-lock-input:focus {
  border-color: var(--brand-500);
  box-shadow: var(--shadow-focus);
}
.app-lock-input:disabled {
  opacity: 0.6;
}
.app-lock-code-input {
  font-family: ui-monospace, SFMono-Regular, Consolas, 'Liberation Mono', monospace;
  letter-spacing: 0.06em;
  text-align: center;
}
.app-lock-error {
  margin: 0;
  font-size: 0.75rem;
  color: var(--c-red);
  text-align: left;
}
.app-lock-btn {
  width: 100%;
  padding: 9px 12px;
  border: none;
  border-radius: var(--radius-md);
  background: var(--brand-500);
  color: var(--text-on-accent);
  font-size: 0.875rem;
  font-weight: 600;
  cursor: pointer;
  transition: filter 0.15s, transform 0.12s;
}
.app-lock-btn:hover:not(:disabled) {
  filter: brightness(1.06);
}
.app-lock-btn:active:not(:disabled) {
  transform: scale(0.98);
}
.app-lock-btn:disabled {
  opacity: 0.55;
  cursor: default;
}
.app-lock-link {
  margin-top: 14px;
  padding: 2px 4px;
  border: none;
  background: transparent;
  color: var(--brand-500);
  font-size: 0.75rem;
  cursor: pointer;
}
.app-lock-link:hover {
  text-decoration: underline;
}
.app-lock-code {
  width: 100%;
  margin-bottom: 2px;
}
.app-lock-warn {
  margin: 10px 0 14px;
  font-size: 0.75rem;
  line-height: 1.5;
  color: var(--text-3);
}

@keyframes app-lock-fade {
  from {
    opacity: 0;
  }
  to {
    opacity: 1;
  }
}
@keyframes app-lock-shake {
  10%,
  90% {
    transform: translateX(-1px);
  }
  20%,
  80% {
    transform: translateX(2px);
  }
  30%,
  50%,
  70% {
    transform: translateX(-4px);
  }
  40%,
  60% {
    transform: translateX(4px);
  }
}
</style>
