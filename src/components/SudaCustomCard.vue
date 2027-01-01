<script setup lang="ts">
import { computed, inject, ref } from 'vue'
import { Boxes, File as FileIcon, Globe, Settings2 } from '@lucide/vue'
import { useStore } from '../stores/workbench'
import { useSudaContextMenu } from '../composables/useSudaContextMenu'
import {
  accentFor,
  CATEGORY_ICONS,
  iconSrc,
  useResourceIcon,
} from '../composables/useResourceIcon'
import { useSudaDrag } from '../composables/useSudaDrag'
import {
  sudaCustomConfigured,
  sudaCustomItems,
} from '../utils/sudaCustom'
import type { Resource } from '../api/tauri'
import ContextMenu from './ContextMenu.vue'
import SudaFormDialog, { type ResourceFormPayload } from './SudaFormDialog.vue'

/**
 * 工作台「自定义速达」卡片（槽位 suda1..suda4，模块库各自独立条目）：
 * 一格可点击的快捷启动网格——内容来源在配置弹窗里选（手动挑选 / 整个大类 / 指定小类），
 * 点击条目走 store.launchResource（与速达页同一链路：最近使用、网页打开方式分流全生效）。
 * 内容过滤/排序唯一实现在 utils/sudaCustom.ts，与编辑器缩印共用（口径铁律）。
 *
 * 卡片支持长按 / 按住拖拽排序（2026-12-16，复用速达页的 useSudaDrag 指针实现）：
 * 落盘按来源分流——手动挑选 = 改配置里的 resource_ids；大类 / 小类 / 分区 = 全局 sort_order
 * 的子序列（与速达页同口径：这里拖一下，速达页对应筛选里的顺序同步变化，子集外的资源不动）。
 *
 * 条目右键菜单与速达页资源卡片同一份实现（useSudaContextMenu，2026-12-30）：打开 / 提权 / 所在位置 /
 * 网页多开 / 移动到分区 / 编辑 / 删除逐项一致；「编辑」打开本卡片自己挂的资源表单弹窗。
 */
const props = defineProps<{
  slotId: string
  title?: string
  hideTitle?: boolean
}>()

const emit = defineEmits<{ (e: 'configure'): void }>()

const store = useStore()

const showToast = inject<(msg: string, action?: { label: string; onClick: () => void }) => void>(
  'showToast',
  () => {},
)

const cfg = computed(() => store.sudaCustomConfigOf(props.slotId))
const items = computed(() => sudaCustomItems(cfg.value, store.state.resources))
const configured = computed(() => sudaCustomConfigured(cfg.value))

const { showImageIcon, showWebFallbackIcon, iconText, onIconError } =
  useResourceIcon()

// ---- 拖拽排序（两个及以上条目才有意义）----
const gridRef = ref<HTMLElement | null>(null)
const { draggingId, dragOffset, dragOrigin, dropBeforeId, dropAtEnd, onCardPointerDown, swallowClick } =
  useSudaDrag({
    gridRef,
    items,
    enabled: () => items.value.length > 1,
    reorder: (ids) => void onReorder(ids),
    cardSelector: '.sc-item',
  })

async function onReorder(ids: number[]) {
  const c = cfg.value
  if (!c) return
  if (c.source === 'pinned') {
    // 手动挑选：展示顺序就是配置里的 resource_ids，拖拽直接改写（已删除的 id 顺手清掉）
    await store.saveSudaCustomModule({ ...c, resource_ids: ids })
  } else {
    await store.reorderResourcesVisible(ids)
  }
}

/** 被拖卡片跟手飞行的位移：拖拽中卡片 absolute，先平移回原位再叠加指针位移；
 *  用独立 translate 属性而非 transform——跟手必须即时，不进 transition 列表 */
function dragStyleOf(r: Resource) {
  if (draggingId.value !== r.id) return {}
  const x = dragOrigin.value.x + dragOffset.value.x
  const y = dragOrigin.value.y + dragOffset.value.y
  return { translate: `${x}px ${y}px` }
}

function onCardClick(r: Resource) {
  // 拎起过的那次 click 要吞掉，否则「想拖动排序，结果打开了程序」
  if (swallowClick()) return
  void openResource(r)
}

function onKeyActivate(r: Resource) {
  void openResource(r)
}

function itemStyle(r: Resource) {
  const a = accentFor(r)
  return {
    '--sc-accent': a.strong,
    '--sc-accent-soft': a.soft,
    '--sc-accent-ink': a.ink,
  }
}

// ---- 右键菜单 + 「编辑」表单：菜单来自 useSudaContextMenu（与速达页同一份实现），
//      点击启动 / 删除撤销也走它返回的 openResource / deleteResource，口径与速达页一致 ----
const formVisible = ref(false)
const editing = ref<Resource | null>(null)
const { menu, openResourceMenu, openResource } = useSudaContextMenu({
  onEdit: (r) => {
    editing.value = r
    formVisible.value = true
  },
})

function onItemContext(e: MouseEvent, r: Resource) {
  // 条目自带资源菜单，截断冒泡：否则工作台容器的「自定义布局」右键菜单会一起弹出、两层叠着
  // （宿主只对 button/input/textarea 等让路，本条目是 div[role=button]）
  e.stopPropagation()
  void openResourceMenu(e, r)
}

/** 表单提交：这里只有右键「编辑」一个入口，弹窗 editing 非空、载荷必带 id；保存成功才关窗 */
async function onFormSubmit(payload: ResourceFormPayload) {
  try {
    if (payload.id != null) {
      await store.editResource({ ...payload, id: payload.id })
      showToast(`已更新「${payload.name}」`)
    }
    formVisible.value = false
  } catch (e) {
    showToast(`保存「${payload.name}」失败：${e instanceof Error ? e.message : String(e)}`)
  }
}
</script>

<template>
  <section class="card suda-custom" :aria-label="title ?? '自定义速达'">
    <header class="sc-header" :class="{ 'hd-float': hideTitle }">
      <h3 v-if="!hideTitle" class="sc-title">
        <Boxes :size="14" :stroke-width="2" aria-hidden="true" />
        <span>{{ title ?? '自定义速达' }}</span>
      </h3>
      <button
        class="sc-setting"
        type="button"
        title="配置内容"
        aria-label="配置内容"
        @click="emit('configure')"
      >
        <Settings2 :size="14" :stroke-width="2" aria-hidden="true" />
      </button>
    </header>

    <div v-if="configured && items.length" ref="gridRef" class="sc-grid">
      <template v-for="r in items" :key="r.id">
        <div v-if="dropBeforeId === r.id" class="sc-drop-slot" aria-hidden="true" />
        <!-- 卡片是 div[role=button] 而非 <button>：useSudaDrag 把按钮上的按下当作控件点击、
             不进入拖拽（速达页 .suda-card 同款）。图标 <img> 禁拖，防原生拖拽被 Tauri 拦截 -->
        <div
          class="sc-item"
          :class="{ 'is-dragging': draggingId === r.id }"
          :data-id="r.id"
          role="button"
          tabindex="0"
          :title="`${r.name}\n${r.target}`"
          :style="[itemStyle(r), dragStyleOf(r)]"
          @click="onCardClick(r)"
          @pointerdown="onCardPointerDown(r, $event)"
          @contextmenu="onItemContext($event, r)"
          @dragstart.prevent
          @keydown.enter="onKeyActivate(r)"
          @keydown.space.prevent="onKeyActivate(r)"
        >
          <span class="sc-icon" :class="{ 'has-img': showImageIcon(r) }">
            <img
              v-if="showImageIcon(r)"
              class="sc-img"
              :src="iconSrc(r.icon!)"
              alt=""
              draggable="false"
              @error="onIconError(r)"
            />
            <Globe
              v-else-if="showWebFallbackIcon(r)"
              :size="18"
              :stroke-width="1.7"
              :style="{ color: 'var(--c-green-ink)' }"
              aria-hidden="true"
            />
            <component
              v-else-if="r.kind === 'file'"
              :is="CATEGORY_ICONS[(r.category ?? '其他') as keyof typeof CATEGORY_ICONS] ?? FileIcon"
              :size="18"
              :stroke-width="1.7"
              :style="{ color: 'var(--sc-accent)' }"
              aria-hidden="true"
            />
            <span v-else class="sc-letter" :style="{ color: 'var(--sc-accent-ink)' }">{{
              iconText(r)
            }}</span>
          </span>
          <span class="sc-name">{{ r.name }}</span>
        </div>
      </template>
      <div v-if="dropAtEnd" class="sc-drop-slot" aria-hidden="true" />
    </div>

    <div v-else-if="configured" class="sc-empty">
      <p class="sc-empty-title">这个来源还没有资源</p>
      <p class="sc-empty-sub">先在速达里添加，或点右上角换个来源</p>
    </div>

    <div v-else class="sc-empty">
      <p class="sc-empty-title">还没配置内容</p>
      <p class="sc-empty-sub">点右上角设置，挑选应用 / 网页 / 文件放进来</p>
    </div>

    <!-- 右键菜单：与速达页资源卡片同一份（ContextMenu 自带视口钳制与点击外部/Esc 关闭） -->
    <ContextMenu
      :visible="menu.visible"
      :x="menu.x"
      :y="menu.y"
      :items="menu.items"
      @close="menu.visible = false"
    />
    <!-- 右键「编辑」的资源表单弹窗（仅编辑态） -->
    <SudaFormDialog
      :visible="formVisible"
      :editing="editing"
      :prefill="null"
      @close="formVisible = false"
      @submit="onFormSubmit"
    />
  </section>
</template>

<style scoped>
.suda-custom {
  height: 100%;
  display: flex;
  flex-direction: column;
  padding: 12px;
  min-height: 0;
}
.sc-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  margin-bottom: 8px;
  min-height: 26px;
}
/* 关闭标题：表头整条不占位，动作按钮由全局 .hd-float 悬浮在卡片右上角（见 style.css） */
.sc-title {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 0.8125rem;
  font-weight: 600;
  color: var(--text-1);
  letter-spacing: -0.01em;
  margin: 0;
  min-width: 0;
}
.sc-title span {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.sc-title :deep(svg) {
  color: var(--brand-500);
  flex: none;
}
.sc-setting {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 26px;
  height: 26px;
  flex: none;
  border: none;
  border-radius: var(--radius-sm);
  background: transparent;
  color: var(--text-3);
  cursor: pointer;
  transition: background 0.18s, color 0.18s;
}
.sc-setting:hover {
  background: var(--bg-card-soft);
  color: var(--brand-500);
}
.sc-grid {
  flex: 1;
  min-height: 0;
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(56px, 1fr));
  gap: 6px;
  align-content: start;
  overflow-y: auto;
  overflow-x: hidden;
  overscroll-behavior: contain;
  /* 滚动条（12px，透明轨道）叠在 6px 内缩上，不挤占网格列宽（同 CountdownCard 口径） */
  padding-right: 6px;
  margin-right: -6px;
  /* 被拖卡片拖拽期间 position:absolute，这里当它的定位上下文 */
  position: relative;
}
.sc-item {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 4px;
  padding: 6px 2px;
  border: none;
  border-radius: var(--radius-md);
  background: transparent;
  cursor: pointer;
  min-width: 0;
  transition: background 0.15s, transform 0.15s;
}
.sc-item:hover {
  background: var(--bg-card-soft);
}
.sc-item:active {
  transform: scale(0.94);
}
/* 拖拽排序（与速达页 .suda-card.is-dragging 同款）：脱离文档流跟手飞行，腾出的格子由
   .sc-drop-slot 补上、网格项数恒为 N（否则插槽多占一格把整片网格挤到下一行）；
   浮起放大与阴影走短过渡，位移走独立 translate 属性即时跟手 */
.sc-item.is-dragging {
  position: absolute;
  top: 0;
  left: 0;
  transition: scale 0.12s ease-out, box-shadow 0.12s ease-out;
  scale: 1.04;
  z-index: 60;
  cursor: grabbing;
  /* 飞行时给实心底：卡片常态透明，叠在别的卡片上会糊成一片 */
  background: var(--bg-card-solid);
  box-shadow: var(--shadow-dock);
}
.sc-item.is-dragging:active {
  /* 按住的 :active 缩放与拖拽的浮起放大叠加会抖，拖拽中位置完全由指针决定 */
  transform: none;
}
.sc-drop-slot {
  align-self: stretch;
  min-height: 64px;
  border: 2px dashed var(--brand-500);
  border-radius: var(--radius-md);
  background: color-mix(in srgb, var(--brand-500) 6%, transparent);
}
.sc-icon {
  width: 34px;
  height: 34px;
  display: flex;
  align-items: center;
  justify-content: center;
  border-radius: var(--radius-md);
  background: var(--sc-accent-soft);
  overflow: hidden;
  flex: none;
}
/* 图片图标不铺强调色底：程序图标四周常带透明留白、圆形图标四角透明，
 * 铺底会透出一圈色边。与最近使用（RecentBar）同口径：底色只给首字母/内置图标 */
.sc-icon.has-img {
  background: transparent;
}
.sc-img {
  width: 100%;
  height: 100%;
  object-fit: cover;
}
.sc-letter {
  font-size: 0.9375rem;
  font-weight: 700;
  line-height: 1;
}
.sc-name {
  max-width: 100%;
  font-size: 0.6875rem;
  line-height: 1.2;
  color: var(--text-2);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.sc-empty {
  flex: 1;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 6px;
  text-align: center;
}
.sc-empty-title {
  margin: 0;
  font-size: 0.8125rem;
  font-weight: 600;
  color: var(--text-2);
}
.sc-empty-sub {
  margin: 0;
  font-size: 0.6875rem;
  color: var(--text-4);
}
</style>
