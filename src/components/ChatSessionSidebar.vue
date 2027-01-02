<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { BookOpen, Pencil, Plus, Trash2 } from '@lucide/vue'
import type ChatPanel from './ChatPanel.vue'
import type { ChatSession } from '../api/tauri'
import KbScopeSwitcher from './KbScopeSwitcher.vue'
import WorkspaceSwitcher from './WorkspaceSwitcher.vue'

/**
 * 「AI 助手」视图的左侧会话列表（自 ChatView 拆出，见约定 33）：
 * 宿主常驻的 chat-layer 容器里与唯一 ChatPanel 并排（view 形态才显示）。
 * 会话状态由 ChatPanel 自持（同一 SQLite），实例经 props 传入，这里只做列表交互；
 * 顶部是工作区切换器（ADR 0018）：列表只显示当前工作区的会话，跨工作区找会话走全局搜索；
 * defineExpose 暴露的 ref 属性（sessions / activeSessionId）访问时自动解包。
 */

const props = defineProps<{
  /** 常驻 ChatPanel 的实例（宿主持有模板 ref，挂载前为 null，方法调用全部 ?. 防御） */
  panel: InstanceType<typeof ChatPanel> | null
}>()

const sessions = computed<ChatSession[]>(() => props.panel?.visibleSessions ?? [])
const activeSessionId = computed<number | null>(() => props.panel?.activeSessionId ?? null)
const workspaces = computed(() => props.panel?.workspaces ?? [])
const activeWorkspaceId = computed<number | null>(() => props.panel?.activeWorkspaceId ?? null)

function onSwitchWorkspace(id: number) {
  props.panel?.switchWorkspace(id)
}
function onCreateWorkspace() {
  void props.panel?.createWorkspace()
}
function onOpenDir(id: number) {
  void props.panel?.openWorkspaceDir(id)
}
function onRenameWorkspace(id: number, name: string) {
  void props.panel?.renameWorkspace(id, name)
}
function onRelocateWorkspace(id: number) {
  void props.panel?.relocateWorkspace(id)
}
function onDeleteWorkspace(id: number) {
  void props.panel?.deleteWorkspace(id)
}
function onRebuildDefault() {
  void props.panel?.rebuildDefaultWorkspaceDir()
}

// 重命名态跨工作区 / 会话消失时收起（避免 input 悬空指向不存在的会话）
watch(sessions, (list) => {
  if (renamingId.value !== null && !list.some((s) => s.id === renamingId.value)) {
    renamingId.value = null
    renameDraft.value = ''
  }
})

function onNew() {
  void props.panel?.createSession()
}
function onPick(id: number) {
  void props.panel?.openSession(id)
}
function onDelete(id: number) {
  void props.panel?.deleteSession(id)
}

// ---- 行内重命名（速记文件夹树手感）：Enter/失焦保存，Esc 取消 ----
const renamingId = ref<number | null>(null)
const renameDraft = ref('')

function startRename(s: ChatSession) {
  renamingId.value = s.id
  renameDraft.value = s.title
}
function commitRename() {
  const id = renamingId.value
  const title = renameDraft.value
  renamingId.value = null
  renameDraft.value = ''
  if (!id || !title.trim() || title.trim() === sessions.value.find((x) => x.id === id)?.title) return
  void props.panel?.renameSession(id, title)
}
</script>

<template>
  <aside class="cv-side">
    <!-- 知识库问答会话：左上角显示「知识库」（非独立工作区），下拉切换知识库范围 -->
    <KbScopeSwitcher
      v-if="panel?.kbOn"
      class="cv-ws"
      :options="panel.kbScopeOptions"
      :model-value="panel.kbScopeValue"
      :scope-label="panel.kbScopeLabel"
      @update:model-value="panel.onKbScopeSelect"
    />
    <WorkspaceSwitcher
      v-else
      class="cv-ws"
      :workspaces="workspaces"
      :model-value="activeWorkspaceId"
      @update:model-value="onSwitchWorkspace"
      @create="onCreateWorkspace"
      @open-dir="onOpenDir"
      @rename="onRenameWorkspace"
      @relocate="onRelocateWorkspace"
      @delete="onDeleteWorkspace"
      @rebuild-default="onRebuildDefault"
    />
    <button class="cv-new" type="button" @click="onNew">
      <Plus :size="14" :stroke-width="2" aria-hidden="true" />
      新建会话
    </button>

    <div class="cv-list" role="listbox" aria-label="会话列表">
      <div
        v-for="s in sessions"
        :key="s.id"
        class="cv-item"
        :class="{ on: s.id === activeSessionId }"
        role="option"
        :aria-selected="s.id === activeSessionId"
        @click="onPick(s.id)"
      >
        <template v-if="renamingId === s.id">
          <input
            v-model="renameDraft"
            class="cv-rename"
            type="text"
            maxlength="60"
            aria-label="重命名会话"
            @click.stop
            @keydown.enter.prevent="commitRename"
            @keydown.esc="renamingId = null"
            @blur="commitRename"
          />
        </template>
        <template v-else>
          <span class="cv-item-title" :title="s.title">{{ s.title }}</span>
          <BookOpen v-if="s.kb_scope" class="cv-kb-mark" :size="12" :stroke-width="2" aria-label="知识库问答" />
          <span class="cv-item-ops" @click.stop>
            <button class="cv-op" type="button" title="重命名" @click="startRename(s)">
              <Pencil :size="12" :stroke-width="2" aria-hidden="true" />
            </button>
            <button class="cv-op danger" type="button" title="删除会话" @click="onDelete(s.id)">
              <Trash2 :size="12" :stroke-width="2" aria-hidden="true" />
            </button>
          </span>
        </template>
      </div>
      <p v-if="sessions.length === 0" class="cv-empty">当前工作区还没有会话，点上方「新建会话」开始</p>
    </div>
  </aside>
</template>

<style scoped>
.cv-side {
  /* 固定宽度（原 ChatView 的 260px 口径）：view 态的 .chat-dock 是 flex 容器，
     不定宽时 flex-basis auto 会跟着最长会话标题撑宽、挤压右侧面板；
     标题超出由 .cv-item-title 省略，悬停经原生 title 看全文（口径同速记文件夹树） */
  flex: none;
  width: 260px;
  display: flex;
  flex-direction: column;
  gap: 10px;
  min-height: 0;
  /* 左/顶贴边（与速记等视图同口径），仅留右侧 10px 隔开面板、底部 12px */
  padding: 0 10px 12px 0;
}
/* 侧栏里的工作区切换器占满一行（头部形态是自适应宽）：类落在子组件单根上，按钮再撑满并加底色 */
.cv-ws {
  flex: none;
  width: 100%;
  max-width: none;
}
.cv-ws :deep(.ws-btn) {
  justify-content: flex-start;
  padding: 6px 8px;
  border-color: var(--border-soft);
  background: var(--bg-card-soft);
}
.cv-ws :deep(.kbsw-btn) {
  justify-content: flex-start;
  padding: 6px 8px;
  border-color: var(--border-soft);
  background: var(--bg-card-soft);
}
.cv-new {
  flex: none;
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 6px;
  padding: 8px 12px;
  border: 1px solid var(--border-soft);
  border-radius: var(--radius-md);
  background: var(--bg-card-soft);
  color: var(--text-1);
  font-size: 0.8125rem;
  font-family: inherit;
  cursor: pointer;
  transition: background 0.15s, color 0.15s, border-color 0.15s;
}
.cv-new:hover {
  background: var(--brand-50);
  color: var(--brand-500);
  border-color: color-mix(in srgb, var(--brand-500) 35%, transparent);
}
.cv-list {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.cv-item {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 7px 10px;
  border-radius: var(--radius-sm);
  cursor: pointer;
  transition: background 0.12s;
}
.cv-item:hover {
  background: var(--bg-card-soft);
}
.cv-item.on {
  background: var(--brand-50);
}
.cv-item-title {
  flex: 1;
  min-width: 0;
  font-size: 0.8125rem;
  color: var(--text-1);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.cv-item.on .cv-item-title {
  font-weight: 600;
  color: var(--brand-500);
}
.cv-kb-mark {
  flex: none;
  color: var(--brand-500);
  opacity: .85;
}
.cv-item-ops {
  flex: none;
  /* 常驻占位 + 透明隐藏：此前 display:none ↔ inline-flex 翻转让行高（按钮 22px >
     标题行盒 ~19.5px）与标题截断点随 hover 变化，列表项悬停跳动；
     visibility:hidden 不参与命中测试，悬停不会误触不可见按钮 */
  visibility: hidden;
  display: inline-flex;
  gap: 2px;
  opacity: 0;
  transition: opacity 0.12s;
}
.cv-item:hover .cv-item-ops,
.cv-item.on:hover .cv-item-ops {
  visibility: visible;
  opacity: 1;
}
.cv-op {
  width: 22px;
  height: 22px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  border: none;
  border-radius: var(--radius-sm);
  background: transparent;
  color: var(--text-3);
  cursor: pointer;
  padding: 0;
  font-family: inherit;
  transition: background 0.12s, color 0.12s;
}
.cv-op:hover {
  background: var(--bg-card);
  color: var(--text-1);
}
.cv-op.danger:hover {
  color: var(--c-red);
}
.cv-rename {
  flex: 1;
  min-width: 0;
  border: 1px solid var(--brand-500);
  border-radius: var(--radius-sm);
  background: var(--input-bg);
  color: var(--text-1);
  font-size: 0.8125rem;
  font-family: inherit;
  padding: 3px 6px;
  outline: none;
}
.cv-empty {
  margin: 0;
  padding: 18px 8px;
  text-align: center;
  font-size: 0.75rem;
  line-height: 1.6;
  color: var(--text-4);
}
</style>
