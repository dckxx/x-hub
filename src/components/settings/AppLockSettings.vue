<script setup lang="ts">
// 设置 → 常规 → 启动密码：设/改/关密码、两个触发开关、重新生成恢复码。
//
// 状态在 composables/useAppLock.ts 的单例里（主窗口启动时 main.ts 已经初始化过），
// 这里改完密码/开关后同步刷新它；锁屏层（AppLockScreen.vue）读同一份状态。
import { computed, inject, nextTick, onMounted, ref, watch } from 'vue'
import { isTauri, tauriApi } from '../../api/tauri'
import {
  appLock,
  applyAppLockStatus,
  refreshAppLockStatus,
} from '../../composables/useAppLock'
import { useFocusTrap } from '../../composables/useFocusTrap'
import PasswordInput from '../PasswordInput.vue'
import RecoveryCodeBox from '../RecoveryCodeBox.vue'

const showToast = inject<(msg: string) => void>('showToast', () => {})

type DialogKind = 'set' | 'change' | 'disable' | 'recovery'

const dialog = ref<DialogKind | null>(null)
const dialogBusy = ref(false)
const dialogError = ref('')
const currentPwd = ref('')
const newPwd = ref('')
const confirmPwd = ref('')
/** 手动设置的恢复码（留空 = 随机生成） */
const customRecovery = ref('')
/** 只显示一次的恢复码（设置/修改/重置/重新生成后拿到） */
const recoveryCode = ref('')
const optionsBusy = ref(false)

const dialogRef = ref<HTMLElement | null>(null)
const savedBtnRef = ref<HTMLButtonElement | null>(null)

const dialogVisible = computed({
  get: () => dialog.value !== null || recoveryCode.value !== '',
  set: () => {},
})
// 初始焦点交给 focus trap 的默认行为：卡片里第一个可聚焦元素（各分支的第一个输入框 / 按钮）
useFocusTrap(dialogVisible, dialogRef)

// 弹窗切到「请保存恢复码」时焦点 trap 仍处于激活态（active 没变），手动把焦点送到按钮上
watch(recoveryCode, async (code) => {
  if (!code) return
  await nextTick()
  savedBtnRef.value?.focus()
})

const dialogTitle = computed(() => {
  switch (dialog.value) {
    case 'change':
      return '修改启动密码'
    case 'disable':
      return '关闭启动密码'
    case 'recovery':
      return '设置恢复码'
    default:
      return '设置启动密码'
  }
})

function errText(e: unknown, fallback: string): string {
  if (typeof e === 'string' && e.trim()) return e
  if (e instanceof Error && e.message) return e.message
  return fallback
}

function resetDialogFields() {
  currentPwd.value = ''
  newPwd.value = ''
  confirmPwd.value = ''
  customRecovery.value = ''
  dialogError.value = ''
}

function openDialog(kind: DialogKind) {
  resetDialogFields()
  dialog.value = kind
}

function closeDialog() {
  if (dialogBusy.value) return
  dialog.value = null
  dialogError.value = ''
}

function validateNewPassword(): string | null {
  if (newPwd.value.length < 4) return '新密码至少 4 位'
  if (newPwd.value.length > 64) return '新密码最多 64 位'
  if (newPwd.value !== confirmPwd.value) return '两次输入的新密码不一致'
  return null
}

async function submitDialog() {
  if (dialogBusy.value || !dialog.value) return
  dialogError.value = ''
  const kind = dialog.value

  if (kind === 'set' || kind === 'change') {
    const invalid = validateNewPassword()
    if (invalid) {
      dialogError.value = invalid
      return
    }
  }
  if ((kind === 'change' || kind === 'disable' || kind === 'recovery') && !currentPwd.value) {
    dialogError.value = '请输入当前密码'
    return
  }

  dialogBusy.value = true
  const custom = customRecovery.value.trim() || null
  try {
    if (kind === 'set') {
      // 默认两个开关都开（之后可单独关）；用户第一次设置就生效，不用再点开关
      const res = await tauriApi.appLockSetPassword(newPwd.value, true, true, custom)
      dialog.value = null
      recoveryCode.value = res.recoveryCode
      await refreshAppLockStatus()
      showToast('启动密码已设置')
    } else if (kind === 'change') {
      const res = await tauriApi.appLockChangePassword(currentPwd.value, newPwd.value, custom)
      dialog.value = null
      recoveryCode.value = res.recoveryCode
      await refreshAppLockStatus()
      showToast('启动密码已修改，恢复码已更新')
    } else if (kind === 'disable') {
      const st = await tauriApi.appLockDisable(currentPwd.value)
      applyAppLockStatus(st)
      dialog.value = null
      showToast('启动密码已关闭')
    } else if (kind === 'recovery') {
      const res = await tauriApi.appLockNewRecovery(currentPwd.value, custom)
      dialog.value = null
      recoveryCode.value = res.recoveryCode
      showToast('恢复码已更新，旧恢复码已作废')
    }
  } catch (e) {
    dialogError.value = errText(e, '操作失败，请重试')
  } finally {
    dialogBusy.value = false
  }
}

function closeRecoveryCode() {
  recoveryCode.value = ''
}

async function toggleOption(which: 'startup' | 'restore') {
  if (optionsBusy.value) return
  const onStartup = which === 'startup' ? !appLock.onStartup : appLock.onStartup
  const onRestore = which === 'restore' ? !appLock.onRestore : appLock.onRestore
  optionsBusy.value = true
  try {
    const st = await tauriApi.appLockSetOptions(onStartup, onRestore)
    applyAppLockStatus(st)
  } catch (e) {
    showToast(errText(e, '保存失败，请重试'))
  } finally {
    optionsBusy.value = false
  }
}

onMounted(() => {
  // 进设置页时对一次后端状态（别处改过也不至于显示旧值）
  if (isTauri()) void refreshAppLockStatus().catch(() => {})
})
</script>

<template>
  <section id="sv-sec-lock" class="sv-sec" aria-label="启动密码">
    <h3 class="sv-sec-title">启动密码</h3>

    <template v-if="!appLock.hasPassword">
      <div class="setting-row">
        <div class="setting-info">
          <span class="setting-name">启动密码</span>
          <span class="setting-desc">
            设置后，打开 x-hub 或从托盘 / 最小化恢复主窗口时需要输入密码才能进入（只锁主窗口；密码只保存在本机）
          </span>
        </div>
        <button type="button" class="ghost-btn" @click="openDialog('set')">设置密码</button>
      </div>
    </template>

    <template v-else>
      <div class="setting-row">
        <div class="setting-info">
          <span class="setting-name">启动密码</span>
          <span class="setting-desc">
            已设置。密码与恢复码只保存哈希在本机；修改密码会重新生成恢复码，旧恢复码同时作废
          </span>
        </div>
        <div class="app-lock-actions">
          <button type="button" class="ghost-btn" @click="openDialog('change')">修改密码</button>
          <button type="button" class="ghost-btn app-lock-danger" @click="openDialog('disable')">
            关闭密码
          </button>
        </div>
      </div>

      <div class="setting-row">
        <div class="setting-info">
          <span class="setting-name">启动时需要密码</span>
          <span class="setting-desc">打开 x-hub 时先显示锁屏，输入正确密码才能进入</span>
        </div>
        <button
          class="toggle"
          role="switch"
          type="button"
          :aria-checked="appLock.onStartup"
          :class="{ on: appLock.onStartup }"
          :disabled="optionsBusy"
          @click="toggleOption('startup')"
        >
          <span class="toggle-knob"></span>
        </button>
      </div>

      <div class="setting-row">
        <div class="setting-info">
          <span class="setting-name">从托盘或最小化恢复时需要密码</span>
          <span class="setting-desc">
            主窗口隐藏到托盘或最小化后，再次打开时需要重新输入密码
          </span>
        </div>
        <button
          class="toggle"
          role="switch"
          type="button"
          :aria-checked="appLock.onRestore"
          :class="{ on: appLock.onRestore }"
          :disabled="optionsBusy"
          @click="toggleOption('restore')"
        >
          <span class="toggle-knob"></span>
        </button>
      </div>

      <div class="setting-row">
        <div class="setting-info">
          <span class="setting-name">恢复码</span>
          <span class="setting-desc">
            忘记密码时用它重置；只在设置 / 修改 / 重置密码时显示一次。没保存或想换成自己好记的，可以在这里重新设置（需要当前密码），旧的恢复码随即作废
          </span>
        </div>
        <button type="button" class="ghost-btn" @click="openDialog('recovery')">设置恢复码</button>
      </div>
    </template>

    <!-- 设 / 改 / 关密码 / 重新生成恢复码 的输入弹窗 -->
    <Teleport to="body">
      <div
        v-if="dialog"
        class="modal-mask"
        data-floating-surface
        @click.self="closeDialog"
        @keydown.esc="closeDialog"
      >
        <div ref="dialogRef" class="modal-card app-lock-dialog" role="dialog" aria-modal="true">
          <h2 class="app-lock-dialog-title">{{ dialogTitle }}</h2>

          <form class="app-lock-dialog-form" @submit.prevent="submitDialog">
            <template v-if="dialog === 'set' || dialog === 'change'">
              <label v-if="dialog === 'change'" class="field-label">
                当前密码
                <PasswordInput
                  v-model="currentPwd"
                  autocomplete="current-password"
                  :disabled="dialogBusy"
                />
              </label>
              <label class="field-label">
                新密码
                <PasswordInput
                  v-model="newPwd"
                  autocomplete="new-password"
                  placeholder="至少 4 位"
                  :disabled="dialogBusy"
                />
              </label>
              <label class="field-label">
                再输一次新密码
                <PasswordInput
                  v-model="confirmPwd"
                  autocomplete="new-password"
                  :disabled="dialogBusy"
                />
              </label>
              <label class="field-label">
                恢复码（可选）
                <input
                  v-model="customRecovery"
                  class="field-input"
                  type="text"
                  autocomplete="off"
                  spellcheck="false"
                  placeholder="留空自动生成；可手动填（8–32 位字母数字）"
                  :disabled="dialogBusy"
                />
              </label>
              <p class="app-lock-dialog-hint">
                手动设置恢复码时只能包含字母、数字和短横线，至少 8 位；留空则随机生成。修改密码会作废旧恢复码。
              </p>
            </template>

            <template v-else>
              <label class="field-label">
                当前密码
                <PasswordInput
                  v-model="currentPwd"
                  autocomplete="current-password"
                  :disabled="dialogBusy"
                />
              </label>
              <template v-if="dialog === 'recovery'">
                <label class="field-label">
                  新恢复码（可选）
                  <input
                    v-model="customRecovery"
                    class="field-input"
                    type="text"
                    autocomplete="off"
                    spellcheck="false"
                    placeholder="留空自动生成；可手动填（8–32 位字母数字）"
                    :disabled="dialogBusy"
                  />
                </label>
                <p class="app-lock-dialog-hint">
                  旧恢复码会立即作废；留空则随机生成。手动设置只能包含字母、数字和短横线，至少 8 位。
                </p>
              </template>
              <p v-else class="app-lock-dialog-hint">
                关闭后不再需要密码；密码和恢复码的哈希会一并清除
              </p>
            </template>

            <p v-if="dialogError" class="app-lock-dialog-error" role="alert">{{ dialogError }}</p>

            <div class="app-lock-dialog-foot">
              <button type="button" class="ghost-btn" :disabled="dialogBusy" @click="closeDialog">
                取消
              </button>
              <button type="submit" class="pill-btn" :disabled="dialogBusy">
                {{ dialogBusy ? '处理中…' : '确定' }}
              </button>
            </div>
          </form>
        </div>
      </div>
    </Teleport>

    <!-- 恢复码展示（只显示一次）：只能点「我已保存」关掉，点遮罩不关，避免手滑丢掉 -->
    <Teleport to="body">
      <div v-if="recoveryCode" class="modal-mask" data-floating-surface>
        <div
          ref="dialogRef"
          class="modal-card app-lock-dialog"
          role="dialog"
          aria-modal="true"
          aria-label="恢复码"
        >
          <h2 class="app-lock-dialog-title">请保存恢复码</h2>
          <p class="app-lock-dialog-desc">
            忘记密码时用它重置。它只显示这一次，关掉后后端只存哈希、再也查不到。
          </p>
          <div class="app-lock-recovery-wrap">
            <RecoveryCodeBox :code="recoveryCode" />
          </div>
          <p class="app-lock-dialog-hint">
            点右侧小图标可一键复制（不会进剪贴板历史）。如果连恢复码也丢了，只能清除锁屏设置（数据不受影响）。
          </p>
          <div class="app-lock-dialog-foot">
            <button ref="savedBtnRef" type="button" class="pill-btn" @click="closeRecoveryCode">
              我已保存
            </button>
          </div>
        </div>
      </div>
    </Teleport>
  </section>
</template>

<style scoped>
.app-lock-actions {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-shrink: 0;
}
.app-lock-danger {
  color: var(--c-red);
}
.app-lock-dialog {
  width: 380px;
  padding: 20px 22px;
}
.app-lock-dialog-title {
  margin: 0 0 12px;
  font-size: 0.95rem;
  font-weight: 700;
  color: var(--text-1);
}
.app-lock-dialog-form {
  display: flex;
  flex-direction: column;
  gap: 10px;
}
.app-lock-dialog-form .field-label {
  display: flex;
  flex-direction: column;
  gap: 5px;
  font-size: 0.75rem;
  font-weight: 600;
  color: var(--text-3);
}
.app-lock-dialog-desc {
  margin: 0 0 10px;
  font-size: 0.78rem;
  line-height: 1.6;
  color: var(--text-2);
}
.app-lock-dialog-hint {
  margin: 2px 0 0;
  font-size: 0.72rem;
  line-height: 1.6;
  color: var(--text-3);
}
.app-lock-dialog-error {
  margin: 2px 0 0;
  font-size: 0.75rem;
  color: var(--c-red);
}
.app-lock-dialog-foot {
  display: flex;
  justify-content: flex-end;
  gap: 8px;
  margin-top: 14px;
}
.app-lock-recovery-wrap {
  margin: 4px 0 10px;
}
</style>
