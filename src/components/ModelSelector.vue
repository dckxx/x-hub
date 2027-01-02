<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref } from 'vue'
import { Check, ChevronDown, ChevronLeft, ChevronRight } from '@lucide/vue'

export interface ModelSelectorOption {
  value: string
  label: string
  group?: string
}

/**
 * 输入框里的模型 + 推理等级选择器（参考 DSH 的模型菜单形态）：
 * 触发按钮显示「模型名 + 当前推理等级 + 下拉箭头」；
 * 点击弹出菜单：主菜单两行（模型 / 推理等级），点行进入子菜单选择。
 * 模型 = 当前会话选中的模型；推理等级 = 会话级覆盖（'' = 默认，跟随模型配置）。
 */
const props = defineProps<{
  modelValue: string
  options: readonly ModelSelectorOption[]
  thinkingMode: string
  disabled?: boolean
}>()

const emit = defineEmits<{
  (e: 'update:modelValue', value: string): void
  (e: 'update:thinkingMode', value: string): void
}>()

const effortOptions = [
  { value: '', label: '默认' },
  { value: 'off', label: '关闭' },
  { value: 'low', label: '低' },
  { value: 'medium', label: '中' },
  { value: 'high', label: '高' },
] as const

const currentLabel = computed(
  () => props.options.find((o) => o.value === props.modelValue)?.label ?? props.modelValue,
)
const effortLabel = computed(() => {
  const v = props.thinkingMode.trim()
  return effortOptions.find((o) => o.value === v)?.label ?? '默认'
})

/** 按 group 分组（保持出现顺序；空 group 的项归入无标题组） */
const groups = computed(() => {
  const out: { name: string; items: ModelSelectorOption[] }[] = []
  for (const o of props.options) {
    const g = o.group ?? ''
    let bucket = out.find((x) => x.name === g)
    if (!bucket) {
      bucket = { name: g, items: [] }
      out.push(bucket)
    }
    bucket.items.push(o)
  }
  return out
})

const open = ref(false)
/** '' = 主菜单（模型 / 推理等级）；model / effort = 对应子菜单 */
const sub = ref<'' | 'model' | 'effort'>('')
const btnRef = ref<HTMLButtonElement | null>(null)
const popRef = ref<HTMLElement | null>(null)
const pos = ref({ x: 0, y: 0 })

function toggle() {
  if (props.disabled) return
  if (open.value) {
    open.value = false
    return
  }
  void openMenu()
}

async function openMenu() {
  open.value = true
  sub.value = ''
  await nextTick()
  position()
}

function position() {
  const b = btnRef.value?.getBoundingClientRect()
  if (!b) return
  const width = popRef.value?.offsetWidth ?? 280
  const height = popRef.value?.offsetHeight ?? 260
  let x = b.left
  // 默认在按钮上方展开（输入框在底部，空间更充裕）；上方放不下就放下方
  let y = b.top - height - 6
  if (y < 8) y = Math.min(window.innerHeight - height - 8, b.bottom + 6)
  if (x + width > window.innerWidth - 8) x = Math.max(8, window.innerWidth - 8 - width)
  pos.value = { x: Math.max(8, x), y: Math.max(8, y) }
}

function gotoSub(name: 'model' | 'effort') {
  sub.value = name
  void nextTick().then(position)
}

function pickModel(v: string) {
  emit('update:modelValue', v)
  open.value = false
}

function pickEffort(v: string) {
  emit('update:thinkingMode', v)
  open.value = false
}

function onDocMouseDown(e: MouseEvent) {
  if (!open.value) return
  const t = e.target as Node
  if (popRef.value?.contains(t) || btnRef.value?.contains(t)) return
  open.value = false
}

function onWindowKeydown(e: KeyboardEvent) {
  if (open.value && e.key === 'Escape') {
    open.value = false
    btnRef.value?.focus()
  }
}

onMounted(() => {
  document.addEventListener('mousedown', onDocMouseDown)
  window.addEventListener('keydown', onWindowKeydown)
})
onBeforeUnmount(() => {
  document.removeEventListener('mousedown', onDocMouseDown)
  window.removeEventListener('keydown', onWindowKeydown)
})
</script>

<template>
  <div class="ms-root">
    <button
      ref="btnRef"
      class="ms-btn"
      type="button"
      :disabled="disabled"
      :aria-expanded="open"
      aria-haspopup="menu"
      :title="`模型：${currentLabel} · 推理等级：${effortLabel}`"
      @click="toggle"
    >
      <span class="ms-name">{{ currentLabel }}</span>
      <span class="ms-effort">{{ effortLabel }}</span>
      <ChevronDown :size="12" class="ms-chev" :class="{ open }" aria-hidden="true" />
    </button>

    <Teleport to="body">
      <Transition name="mspop">
        <div
          v-if="open"
          ref="popRef"
          class="ms-pop"
          :style="{ left: pos.x + 'px', top: pos.y + 'px' }"
          role="menu"
          aria-label="模型与推理等级"
          @click.stop
        >
          <template v-if="sub === ''">
            <button class="ms-row" type="button" role="menuitem" @click="gotoSub('model')">
              <span class="ms-row-label">模型</span>
              <span class="ms-row-value">{{ currentLabel }}</span>
              <ChevronRight :size="12" class="ms-row-chev" aria-hidden="true" />
            </button>
            <button class="ms-row" type="button" role="menuitem" @click="gotoSub('effort')">
              <span class="ms-row-label">推理等级</span>
              <span class="ms-row-value">{{ effortLabel }}</span>
              <ChevronRight :size="12" class="ms-row-chev" aria-hidden="true" />
            </button>
          </template>
          <template v-else>
            <button class="ms-back" type="button" @click="sub = ''; void nextTick().then(position)">
              <ChevronLeft :size="12" aria-hidden="true" />
              <span>{{ sub === 'model' ? '选择模型' : '推理等级' }}</span>
            </button>
            <div class="ms-list">
              <template v-if="sub === 'model'">
                <template v-for="g in groups" :key="g.name">
                  <div v-if="g.name" class="ms-group">{{ g.name }}</div>
                  <button
                    v-for="o in g.items"
                    :key="o.value"
                    class="ms-item"
                    :class="{ on: o.value === modelValue }"
                    type="button"
                    role="menuitemradio"
                    :aria-checked="o.value === modelValue"
                    @click="pickModel(o.value)"
                  >
                    <span class="ms-item-label">{{ o.label }}</span>
                    <Check v-if="o.value === modelValue" :size="12" aria-hidden="true" />
                  </button>
                </template>
              </template>
              <template v-else>
                <button
                  v-for="o in effortOptions"
                  :key="o.value"
                  class="ms-item"
                  :class="{ on: o.value === thinkingMode.trim() }"
                  type="button"
                  role="menuitemradio"
                  :aria-checked="o.value === thinkingMode.trim()"
                  @click="pickEffort(o.value)"
                >
                  <span class="ms-item-label">{{ o.label }}</span>
                  <Check v-if="o.value === thinkingMode.trim()" :size="12" aria-hidden="true" />
                </button>
              </template>
            </div>
          </template>
        </div>
      </Transition>
    </Teleport>
  </div>
</template>

<style scoped>
.ms-root {
  display: inline-flex;
  min-width: 0;
  max-width: 100%;
}
.ms-btn {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
  max-width: 100%;
  height: 28px;
  padding: 0 8px;
  border: 1px solid transparent;
  border-radius: 8px;
  background: var(--bg-card-soft);
  color: var(--text-1);
  font-size: 0.78rem;
  font-family: inherit;
  cursor: pointer;
  transition: background 0.12s, border-color 0.12s;
}
.ms-btn:hover,
.ms-btn[aria-expanded='true'] {
  background: var(--bg-card);
  border-color: var(--border-soft);
}
.ms-btn:disabled {
  opacity: 0.5;
  cursor: default;
}
.ms-name {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--text-1);
}
.ms-effort {
  flex: none;
  color: var(--text-3);
  font-size: 0.74rem;
}
.ms-chev {
  flex: none;
  color: var(--text-3);
  transition: transform 0.15s ease;
}
.ms-chev.open {
  transform: rotate(180deg);
}

/* 弹层：瞬态表面（允许 backdrop-filter，约定 19），口径同工作区切换器 */
.ms-pop {
  position: fixed;
  z-index: 330;
  width: 280px;
  max-height: 360px;
  display: flex;
  flex-direction: column;
  padding: 6px;
  background: var(--bg-card);
  border: 1px solid var(--border-soft);
  border-radius: var(--radius-md);
  box-shadow: var(--shadow-dock);
  -webkit-backdrop-filter: blur(18px) saturate(160%);
  backdrop-filter: blur(18px) saturate(160%);
}
.ms-row {
  display: flex;
  align-items: center;
  gap: 8px;
  width: 100%;
  padding: 10px;
  border: none;
  border-radius: var(--radius-sm);
  background: transparent;
  color: var(--text-1);
  font-size: 0.82rem;
  font-family: inherit;
  text-align: left;
  cursor: pointer;
}
.ms-row:hover {
  background: var(--bg-card-soft);
}
.ms-row-label {
  flex: none;
  font-weight: 600;
}
.ms-row-value {
  margin-left: auto;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--text-3);
  font-size: 0.78rem;
}
.ms-row-chev {
  flex: none;
  color: var(--text-3);
}
.ms-back {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 7px 10px;
  border: none;
  border-radius: var(--radius-sm);
  background: transparent;
  color: var(--text-3);
  font-size: 0.72rem;
  font-family: inherit;
  text-align: left;
  cursor: pointer;
}
.ms-back:hover {
  background: var(--bg-card-soft);
  color: var(--text-1);
}
.ms-list {
  overflow-y: auto;
  max-height: 300px;
}
.ms-group {
  padding: 6px 10px 2px;
  font-size: 0.6875rem;
  color: var(--text-4);
}
.ms-item {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  width: 100%;
  padding: 8px 10px;
  border: none;
  border-radius: var(--radius-sm);
  background: transparent;
  color: var(--text-2);
  font-size: 0.8rem;
  font-family: inherit;
  text-align: left;
  cursor: pointer;
}
.ms-item:hover {
  background: var(--bg-card-soft);
  color: var(--text-1);
}
.ms-item.on {
  background: var(--brand-50);
  color: var(--brand-500);
}
.ms-item-label {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.mspop-enter-active,
.mspop-leave-active {
  transition: opacity 0.14s ease, transform 0.14s ease;
}
.mspop-enter-from,
.mspop-leave-to {
  opacity: 0;
  transform: translateY(4px) scale(0.98);
}
</style>
