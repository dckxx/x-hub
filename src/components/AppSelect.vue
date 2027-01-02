<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, useId, watch } from 'vue'
import { Check, ChevronDown } from '@lucide/vue'

export interface AppSelectOption {
  value: string
  label: string
  /** 分组标题：同一分组的选项在弹出层中合并展示为「标题 + 选项」 */
  group?: string
}

// 触发器按钮需接收外部 class/style（宽度控制），关闭属性自动继承
defineOptions({ inheritAttrs: false })

const props = defineProps<{
  modelValue: string
  options: readonly AppSelectOption[]
  ariaLabel?: string
  /** 紧凑档：行内小尺寸（工具条 / 时分下拉 / 行内选择）。尺寸由组件自身承担，
   *  使用方只需覆盖宽度这类布局属性，不必再 :deep 抄一遍 min-height/padding/字号 */
  compact?: boolean
  /** 固定文字选项：按最宽选项把触发框撑到刚好显示全（弹层宽度随之保持一致）。
   *  动态选项（模型列表等）不要开，默认弹层宽度 = 触发框宽度 */
  fitOptions?: boolean
  disabled?: boolean
}>()

const emit = defineEmits<{ (e: 'update:modelValue', value: string): void }>()

const open = ref(false)
const activeIndex = ref(0)
const keyboardNav = ref(false)
const triggerRef = ref<HTMLButtonElement | null>(null)
const menuRef = ref<HTMLElement | null>(null)
const popupId = useId()
const pos = ref({ x: 0, y: 0, width: 0, openUp: false })

const selectedLabel = computed(
  () => props.options.find((o) => o.value === props.modelValue)?.label ?? props.modelValue,
)

const fitWidth = ref<number | null>(null)
const fitStyle = computed(() =>
  props.fitOptions && fitWidth.value ? { width: fitWidth.value + 'px' } : undefined,
)

/** 固定文字选项：量出最宽选项，把触发框宽度设成刚好容纳它（弹层宽度 = 触发框宽度） */
function measureFit() {
  if (!props.fitOptions) {
    fitWidth.value = null
    return
  }
  const trigger = triggerRef.value
  if (!trigger) return
  const cs = getComputedStyle(trigger)
  const probe = document.createElement('span')
  probe.style.cssText =
    'position:fixed;left:-99999px;top:-99999px;visibility:hidden;white-space:nowrap;pointer-events:none;'
  probe.style.fontFamily = cs.fontFamily
  probe.style.fontSize = '0.8125rem'
  // 选中项字重 600 是最宽情况，按它量才不会选中后溢出
  probe.style.fontWeight = '600'
  probe.style.letterSpacing = cs.letterSpacing
  document.body.appendChild(probe)
  let maxLabel = 0
  for (const o of props.options) {
    probe.textContent = o.label
    maxLabel = Math.max(maxLabel, probe.getBoundingClientRect().width)
  }
  probe.remove()
  if (maxLabel <= 0) {
    fitWidth.value = null
    return
  }
  // 选项左右 padding 24 + 选中勾 14 + gap 8 + 菜单 padding 12 + 菜单边框 2 = 60
  const width = Math.ceil(maxLabel) + 60
  fitWidth.value = Math.min(width, window.innerWidth - 16)
}

watch(open, async (v) => {
  if (!v) return
  activeIndex.value = Math.max(0, props.options.findIndex((o) => o.value === props.modelValue))
  keyboardNav.value = false
  await nextTick()
  positionMenu()
})

watch(
  () => props.options,
  async () => {
    await nextTick()
    measureFit()
  },
  { deep: true },
)

/** 弹出层定位：宽度与触发框（下拉框）保持一致；下方空间不足时向上展开，并做视口钳制 */
function positionMenu() {
  const trigger = triggerRef.value
  const menu = menuRef.value
  if (!trigger || !menu) return
  const tr = trigger.getBoundingClientRect()
  const gap = 6
  // 视口钳制：极端窄窗口下仍保证右侧留边，溢出文本以省略号兜底
  const menuWidth = Math.min(tr.width, window.innerWidth - 16)
  // 临时按最终宽度测高（模板绑定要等下一次渲染才生效）；offsetWidth 不含 transform，不受滑入动画缩放影响
  const prevWidth = menu.style.width
  menu.style.width = menuWidth + 'px'
  const menuHeight = menu.offsetHeight
  menu.style.width = prevWidth
  const x = Math.max(8, Math.min(tr.left, window.innerWidth - menuWidth - 8))
  const spaceBelow = window.innerHeight - tr.bottom - 8
  const spaceAbove = tr.top - 8
  let y: number
  let openUp = false
  if (spaceBelow >= menuHeight + gap) {
    y = tr.bottom + gap
  } else if (spaceAbove >= menuHeight + gap) {
    y = Math.max(8, tr.top - menuHeight - gap)
    openUp = true
  } else {
    y = Math.max(8, Math.min(tr.bottom + gap, window.innerHeight - menuHeight - 8))
  }
  pos.value = { x, y, width: menuWidth, openUp }
}

function closeMenu() {
  open.value = false
  triggerRef.value?.focus()
}

function selectOption(option: AppSelectOption) {
  emit('update:modelValue', option.value)
  open.value = false
  triggerRef.value?.focus()
}

function onOptionHover(i: number) {
  keyboardNav.value = false
  activeIndex.value = i
}

function onTriggerKeydown(e: KeyboardEvent) {
  if (props.options.length === 0) return
  if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
    e.preventDefault()
    e.stopPropagation()
    if (!open.value) {
      open.value = true
      return
    }
    keyboardNav.value = true
    activeIndex.value =
      e.key === 'ArrowDown'
        ? (activeIndex.value + 1) % props.options.length
        : (activeIndex.value - 1 + props.options.length) % props.options.length
    return
  }
  if (!open.value) return
  if (e.key === 'Escape') {
    e.preventDefault()
    e.stopPropagation()
    closeMenu()
  } else if (e.key === 'Enter' || e.key === ' ') {
    e.preventDefault()
    e.stopPropagation()
    selectOption(props.options[activeIndex.value])
  }
}

// 焦点不在触发器上时的键盘兜底（如鼠标点击打开后的场景）
function onWindowKeydown(e: KeyboardEvent) {
  if (!open.value) return
  if (props.options.length === 0) return
  if (e.key === 'Escape') {
    e.preventDefault()
    e.stopImmediatePropagation()
    closeMenu()
    return
  }
  if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
    e.preventDefault()
    e.stopImmediatePropagation()
    keyboardNav.value = true
    activeIndex.value =
      e.key === 'ArrowDown'
        ? (activeIndex.value + 1) % props.options.length
        : (activeIndex.value - 1 + props.options.length) % props.options.length
  } else if (e.key === 'Enter' || e.key === ' ') {
    e.preventDefault()
    e.stopImmediatePropagation()
    selectOption(props.options[activeIndex.value])
  }
}

function onWindowClick() {
  if (open.value) open.value = false
}

function onWindowResize() {
  if (props.fitOptions) measureFit()
  if (open.value) positionMenu()
}

let scrollRaf = 0

/** 页面/滚动容器滚动时重算弹层位置（scroll 不冒泡，用捕获阶段监听所有滚动容器）；
 *  触发器滚出视口就关闭，避免弹层悬浮在已经没有归属的位置上 */
function onWindowScroll(e: Event) {
  if (!open.value) return
  // 忽略下拉菜单自身滚动（选项多时菜单内部滚动），否则会反复重算位置
  const t = e.target
  if (menuRef.value && t instanceof Node && menuRef.value.contains(t)) return
  if (scrollRaf) return
  scrollRaf = requestAnimationFrame(() => {
    scrollRaf = 0
    if (!open.value) return
    const tr = triggerRef.value?.getBoundingClientRect()
    if (!tr) return
    if (tr.bottom <= 0 || tr.top >= window.innerHeight) {
      open.value = false
      return
    }
    positionMenu()
  })
}

onMounted(() => {
  measureFit()
  window.addEventListener('click', onWindowClick)
  window.addEventListener('keydown', onWindowKeydown)
  window.addEventListener('resize', onWindowResize)
  window.addEventListener('scroll', onWindowScroll, true)
})

onBeforeUnmount(() => {
  window.removeEventListener('click', onWindowClick)
  window.removeEventListener('keydown', onWindowKeydown)
  window.removeEventListener('resize', onWindowResize)
  window.removeEventListener('scroll', onWindowScroll, true)
  if (scrollRaf) cancelAnimationFrame(scrollRaf)
})
</script>

<template>
  <button
    ref="triggerRef"
    v-bind="$attrs"
    :style="fitStyle"
    type="button"
    class="app-select-trigger"
    :class="{ open, 'is-compact': compact }"
    :disabled="disabled"
    :aria-label="ariaLabel"
    :aria-expanded="open"
    aria-haspopup="listbox"
    :aria-controls="open ? popupId : undefined"
    :aria-activedescendant="open ? `${popupId}-opt-${activeIndex}` : undefined"
    @click.stop="open = !open"
    @keydown="onTriggerKeydown"
  >
    <span class="app-select-label" :title="selectedLabel">{{ selectedLabel }}</span>
    <ChevronDown
      class="app-select-chevron"
      :size="14"
      :stroke-width="2"
      aria-hidden="true"
    />
  </button>

  <Teleport to="body">
    <Transition name="menu">
      <div
        v-if="open"
        ref="menuRef"
        :id="popupId"
        class="app-select-menu"
        data-floating-surface
        :class="{ 'open-up': pos.openUp }"
        :style="{ left: pos.x + 'px', top: pos.y + 'px', width: pos.width + 'px' }"
        role="listbox"
        :aria-label="ariaLabel"
        @click.stop
      >
        <template v-for="(option, i) in options" :key="option.value">
          <div
            v-if="option.group && (i === 0 || options[i - 1].group !== option.group)"
            class="app-select-group"
            :title="option.group"
          >
            {{ option.group }}
          </div>
          <button
            :id="`${popupId}-opt-${i}`"
            class="app-select-option"
            :class="{
              active: i === activeIndex,
              keyboard: keyboardNav && i === activeIndex,
              selected: option.value === modelValue,
            }"
            role="option"
            type="button"
            :aria-selected="option.value === modelValue"
            @click="selectOption(option)"
            @mouseenter="onOptionHover(i)"
          >
            <span class="app-select-option-label" :title="option.label">{{ option.label }}</span>
            <Check
              v-if="option.value === modelValue"
              class="app-select-check"
              :size="14"
              :stroke-width="2"
              aria-hidden="true"
            />
          </button>
        </template>
      </div>
    </Transition>
  </Teleport>
</template>

<style scoped>
/* 触发器样式（默认档）。
   注意：本组件模板根是 fragment（触发器 + Teleport），Vue 只把父级 scope id 给单一根元素，
   所以父组件写的 `.xxx-select { … }` scoped 规则匹配不到这里，是死规则。使用方要覆盖内部
   样式必须用 :deep() 穿透（父级容器做前缀），见 DESIGN.md §5「表单控件」。 */
.app-select-trigger {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  min-height: 38px;
  padding: 8px 10px;
  border: 1px solid var(--border-soft);
  border-radius: var(--radius-md);
  background: var(--input-bg);
  color: var(--text-1);
  font-size: 0.8125rem;
  font-family: inherit;
  text-align: left;
  cursor: pointer;
  outline: none;
  transition: border-color 0.15s, box-shadow 0.15s, background 0.15s;
}
.app-select-trigger:hover {
  border-color: color-mix(in srgb, var(--brand-500) 45%, transparent);
}
.app-select-trigger[aria-expanded='true'] {
  border-color: color-mix(in srgb, var(--brand-500) 45%, transparent);
}
.app-select-label {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.app-select-chevron {
  flex-shrink: 0;
  color: var(--text-3);
  transition: transform 0.15s ease-out;
}
.app-select-trigger.open .app-select-chevron {
  transform: rotate(180deg);
}
/* 紧凑档：工具条 / 时分下拉这类行内场景（字号随父级 em 缩放，宽度由使用方按布局定） */
.app-select-trigger.is-compact {
  gap: 4px;
  min-height: 0;
  padding: 3px 6px;
  font-size: 0.75em;
  width: auto;
  justify-content: center;
}
/* 默认 label 是 flex:1，会把值顶到左边缘；紧凑档收缩成内容宽，让「值 + 箭头」整体居中 */
.app-select-trigger.is-compact .app-select-label {
  flex: 0 1 auto;
}
.app-select-trigger:disabled {
  opacity: 0.5;
  cursor: not-allowed;
}
.app-select-trigger:disabled:hover {
  border-color: var(--border-soft);
}

.app-select-menu {
  position: fixed;
  z-index: 300;
  padding: 6px;
  background: var(--bg-card);
  border: 1px solid var(--border-soft);
  border-radius: var(--radius-md);
  box-shadow: var(--shadow-dock);
  -webkit-backdrop-filter: var(--popover-filter);
  backdrop-filter: var(--popover-filter);
}
.app-select-menu.open-up {
  transform-origin: bottom center;
}
.app-select-group {
  padding: 6px 12px 4px;
  font-size: 0.6875rem;
  font-weight: 700;
  letter-spacing: 0.03em;
  color: var(--text-4);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.app-select-option {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  width: 100%;
  padding: 8px 12px;
  border: none;
  border-radius: var(--radius-sm);
  background: transparent;
  color: var(--text-2);
  font-size: 0.8125rem;
  font-family: inherit;
  text-align: left;
  cursor: pointer;
  transition: background 0.12s, color 0.12s;
}
.app-select-option.active {
  background: var(--brand-50);
  color: var(--brand-500);
}
.app-select-option.active.keyboard {
  box-shadow: var(--shadow-focus);
}
.app-select-option.selected {
  color: var(--brand-500);
  font-weight: 600;
}
.app-select-option-label {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.app-select-check {
  flex-shrink: 0;
  color: var(--brand-500);
}

.menu-enter-active,
.menu-leave-active {
  transition: opacity 0.12s ease-out, transform 0.12s ease-out;
}
.menu-enter-from,
.menu-leave-to {
  opacity: 0;
  transform: scale(0.96);
}
</style>
