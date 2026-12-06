<script setup lang="ts">
import {
  computed,
  inject,
  nextTick,
  onBeforeUnmount,
  onMounted,
  ref,
  toRef,
  watch,
  type ComponentPublicInstance,
} from 'vue'
import { Pencil, Pin, Plus, Trash2, X } from 'lucide-vue-next'
import { useFocusTrap } from '../composables/useFocusTrap'
import { useStore } from '../stores/workbench'
import { isTauri, tauriApi } from '../api/tauri'

const props = defineProps<{ visible: boolean }>()
const emit = defineEmits<{ (e: 'close'): void }>()

const cardRef = ref<HTMLElement | null>(null)
useFocusTrap(toRef(props, 'visible'), cardRef)

const showToast = inject<(msg: string, action?: { label: string; onClick: () => void }) => void>(
  'showToast',
  () => {},
)
const store = useStore()

/** store.state 是 readonly() 深只读代理：顶层与嵌套数组都只读。
 *  这些 handler 只读不写，用结构类型接收，避免到处写 DeepReadonly<Snippet> */
type SnippetRO = {
  readonly id: number
  readonly title: string
  readonly content: string
  readonly tags?: readonly string[]
  readonly is_pinned: boolean
}

// ---- 顶部新增表单 ----
const adding = ref(false)
const newTitle = ref('')
const newContent = ref('')
const newTitleRef = ref<HTMLInputElement | null>(null)

// ---- 类型标签 ----
/** 全库已有标签名（去重）：弹窗顶部「已有标签」行的数据源，也是新建/编辑时的候选。
 *  每次打开弹窗重拉一次（可能在别处新建过提示词/改过标签） */
const knownTags = ref<string[]>([])
/** 当前筛选选中的标签（空数组 = 不过滤）；与看板/待办同款「多选 OR」语义 */
const tagFilter = ref<string[]>([])
/** 新增表单里选中的标签 */
const newTags = ref<string[]>([])
/** 行内编辑里选中的标签 */
const editTags = ref<string[]>([])
/** 新建标签的输入框（新增表单与行内编辑各一个，避免相互干扰） */
const newTagInput = ref('')
const editTagInput = ref('')

async function loadKnownTags() {
  try {
    if (isTauri()) knownTags.value = await tauriApi.listSnippetTags()
    else {
      // 浏览器预览：从当前列表就地归并
      const set = new Set<string>()
      for (const s of store.state.snippets) for (const t of s.tags ?? []) set.add(t)
      knownTags.value = [...set]
    }
  } catch {
    // 读取失败沿用上次结果，不影响主流程
  }
}

/** 点候选标签：已选则取消，未选则加入（上限与后端一致，12 个） */
function toggleTag(list: 'new' | 'edit', name: string) {
  const target = list === 'new' ? newTags : editTags
  const i = target.value.indexOf(name)
  if (i >= 0) target.value.splice(i, 1)
  else if (target.value.length < 12) target.value.push(name)
}

/** 新建标签：从输入框取名字，加入候选池并选中。同名（忽略大小写）不重复创建 */
function commitNewTag(list: 'new' | 'edit') {
  const inputRef = list === 'new' ? newTagInput : editTagInput
  const raw = inputRef.value.trim()
  if (!raw) return
  // 与后端 encode_tags 同口径：逗号会破坏落库格式，转空格；超长按字符截断
  const name = raw.replace(/[,，]/g, ' ').trim().slice(0, 24)
  if (!name) return
  const exists = knownTags.value.find((t) => t.toLowerCase() === name.toLowerCase())
  const canonical = exists ?? name
  if (!exists) knownTags.value.push(canonical)
  const target = list === 'new' ? newTags : editTags
  if (!target.value.includes(canonical) && target.value.length < 12) target.value.push(canonical)
  inputRef.value = ''
}

/** 列表按当前标签筛选（OR：任一命中即显示） */
const visibleSnippets = computed(() => {
  const want = tagFilter.value
  if (!want.length) return store.state.snippets
  return store.state.snippets.filter((s) => (s.tags ?? []).some((t) => want.includes(t)))
})

function toggleTagFilter(name: string) {
  const i = tagFilter.value.indexOf(name)
  if (i >= 0) tagFilter.value.splice(i, 1)
  else tagFilter.value.push(name)
}

/** 每个标签挂着几条提示词（chip 计数 = 点它会筛出多少条） */
const tagCounts = computed(() => {
  const map = new Map<string, number>()
  for (const s of store.state.snippets) {
    for (const t of s.tags ?? []) map.set(t, (map.get(t) ?? 0) + 1)
  }
  return map
})

// ---- 行内编辑 ----
const editingId = ref<number | null>(null)
const editTitle = ref('')
const editContent = ref('')
const editTitleRef = ref<HTMLInputElement | null>(null)
function setEditTitle(el: Element | ComponentPublicInstance | null) {
  editTitleRef.value = el instanceof HTMLInputElement ? el : null
}

const canAddSave = computed(
  () => newTitle.value.trim() !== '' && newContent.value.trim() !== '',
)
const canEditSave = computed(
  () => editTitle.value.trim() !== '' && editContent.value.trim() !== '',
)

function openAdd() {
  editingId.value = null
  adding.value = true
  void nextTick(() => newTitleRef.value?.focus())
}

async function saveAdd() {
  const title = newTitle.value.trim()
  const content = newContent.value.trim()
  if (!title || !content) return
  // 输入框里还没回车的标签顺手收编（用户填了名字直接点保存的常见路径）
  if (newTagInput.value.trim()) commitNewTag('new')
  await store.addSnippet(title, content, [...newTags.value])
  void loadKnownTags()
  cancelAdd()
  showToast('已添加')
}

function cancelAdd() {
  adding.value = false
  newTitle.value = ''
  newContent.value = ''
  newTags.value = []
  newTagInput.value = ''
}

function startEdit(s: SnippetRO) {
  adding.value = false
  editingId.value = s.id
  editTitle.value = s.title
  editContent.value = s.content
  editTags.value = [...(s.tags ?? [])]
  editTagInput.value = ''
  void nextTick(() => editTitleRef.value?.focus())
}

async function saveEdit(s: SnippetRO) {
  const title = editTitle.value.trim()
  const content = editContent.value.trim()
  if (!title || !content) return
  if (editTagInput.value.trim()) commitNewTag('edit')
  await store.editSnippet(s.id, title, content, [...editTags.value])
  void loadKnownTags()
  editingId.value = null
  showToast('已保存')
}

function cancelEdit() {
  editingId.value = null
  editTags.value = []
  editTagInput.value = ''
}

async function togglePin(s: SnippetRO) {
  await store.toggleSnippetPin(s.id)
}

async function remove(s: SnippetRO) {
  await store.removeSnippet(s.id)
  if (editingId.value === s.id) editingId.value = null
  showToast('已删除', {
    label: '撤销',
    onClick: async () => {
      await store.addSnippet(s.title, s.content, [...(s.tags ?? [])])
      void loadKnownTags()
      showToast('已恢复提示词')
    },
  })
}

function onKeydown(e: KeyboardEvent) {
  if (e.key === 'Escape' && props.visible) emit('close')
}

onMounted(() => window.addEventListener('keydown', onKeydown))
onBeforeUnmount(() => window.removeEventListener('keydown', onKeydown))

// 关闭时重置表单状态，保证下次打开干净
watch(
  () => props.visible,
  (v) => {
    if (v) {
      void loadKnownTags()
      return
    }
    adding.value = false
    newTitle.value = ''
    newContent.value = ''
    editingId.value = null
    editTitle.value = ''
    editContent.value = ''
    newTags.value = []
    editTags.value = []
    newTagInput.value = ''
    editTagInput.value = ''
    // 筛选保留：关掉弹窗再打开还停在原来的分类上，符合「继续看这一类」的预期
  },
)
</script>

<template>
  <Teleport to="body">
    <Transition name="mask">
      <div v-if="visible" class="modal-mask">
        <div
          ref="cardRef"
          class="modal-card pm-card"
          role="dialog"
          aria-label="提示词管理"
          aria-modal="true"
        >
          <div class="pm-head">
            <div class="pm-head-title">
              <h2 class="dialog-title">提示词管理</h2>
              <button
                v-if="!adding"
                class="icon-btn pm-head-add"
                type="button"
                title="新增提示词"
                aria-label="新增提示词"
                @click="openAdd"
              >
                <Plus :size="15" :stroke-width="2" />
              </button>
            </div>
            <button class="icon-btn" title="关闭" aria-label="关闭" @click="emit('close')">
              <X :size="14" :stroke-width="2" />
            </button>
          </div>

          <!-- 已有标签筛选行：默认没有标签时整行不出现；多选 OR 语义，chip 上带计数 -->
          <div v-if="knownTags.length" class="pm-tagbar">
            <span class="pm-tagbar-label">标签</span>
            <button
              v-for="t in knownTags"
              :key="t"
              type="button"
              class="pm-tag-chip"
              :class="{ on: tagFilter.includes(t) }"
              :title="`按「${t}」筛选（再点取消）`"
              @click="toggleTagFilter(t)"
            >
              {{ t }}<span class="cnt">{{ tagCounts.get(t) ?? 0 }}</span>
            </button>
            <button
              v-if="tagFilter.length"
              type="button"
              class="pm-tag-clear"
              title="清除标签筛选"
              @click="tagFilter = []"
            >
              清除
            </button>
          </div>

          <!-- 新增表单 -->
          <div v-if="adding" class="pm-form">
            <input
              ref="newTitleRef"
              v-model="newTitle"
              class="field-input"
              type="text"
              maxlength="80"
              placeholder="提示词标题"
              @keydown.esc="cancelAdd"
            />
            <textarea
              v-model="newContent"
              class="pm-textarea"
              rows="3"
              placeholder="提示词内容"
              spellcheck="false"
              @keydown.esc="cancelAdd"
            ></textarea>
            <!-- 类型标签：点已有标签即选中/取消；右侧输入框可新建（回车加入并选中） -->
            <div class="pm-tag-picker">
              <div v-if="knownTags.length" class="pm-tag-picker-chips">
                <button
                  v-for="t in knownTags"
                  :key="t"
                  type="button"
                  class="pm-tag-chip"
                  :class="{ on: newTags.includes(t) }"
                  @click="toggleTag('new', t)"
                >
                  {{ t }}
                </button>
              </div>
              <div class="pm-tag-new">
                <input
                  v-model="newTagInput"
                  class="field-input pm-tag-new-input"
                  type="text"
                  maxlength="24"
                  placeholder="新建标签，回车加入"
                  @keydown.enter.prevent="commitNewTag('new')"
                  @keydown.esc="cancelAdd"
                />
                <button
                  type="button"
                  class="pm-tag-new-btn"
                  :disabled="!newTagInput.trim()"
                  @click="commitNewTag('new')"
                >
                  加入
                </button>
              </div>
              <div v-if="newTags.length" class="pm-tag-selected">
                <span class="pm-tag-selected-label">已选</span>
                <button
                  v-for="t in newTags"
                  :key="t"
                  type="button"
                  class="pm-tag-chip on"
                  :title="`移除「${t}」`"
                  @click="toggleTag('new', t)"
                >
                  {{ t }}<X :size="9" :stroke-width="2.6" aria-hidden="true" />
                </button>
              </div>
            </div>
            <div class="pm-form-actions">
              <button class="ghost-btn" type="button" @click="cancelAdd">取消</button>
              <button class="pill-btn" type="button" :disabled="!canAddSave" @click="saveAdd">
                保存
              </button>
            </div>
          </div>

          <div v-if="visibleSnippets.length > 0" class="pm-list">
            <div
              v-for="s in visibleSnippets"
              :key="s.id"
              class="pm-row"
              :class="{ editing: editingId === s.id }"
            >
              <template v-if="editingId === s.id">
                <div class="pm-form">
                  <input
                    :ref="setEditTitle"
                    v-model="editTitle"
                    class="field-input"
                    type="text"
                    maxlength="80"
                    placeholder="提示词标题"
                    @keydown.esc="cancelEdit"
                  />
                  <textarea
                    v-model="editContent"
                    class="pm-textarea"
                    rows="3"
                    placeholder="提示词内容"
                    spellcheck="false"
                    @keydown.esc="cancelEdit"
                  ></textarea>
                  <div class="pm-tag-picker">
                    <div v-if="knownTags.length" class="pm-tag-picker-chips">
                      <button
                        v-for="t in knownTags"
                        :key="t"
                        type="button"
                        class="pm-tag-chip"
                        :class="{ on: editTags.includes(t) }"
                        @click="toggleTag('edit', t)"
                      >
                        {{ t }}
                      </button>
                    </div>
                    <div class="pm-tag-new">
                      <input
                        v-model="editTagInput"
                        class="field-input pm-tag-new-input"
                        type="text"
                        maxlength="24"
                        placeholder="新建标签，回车加入"
                        @keydown.enter.prevent="commitNewTag('edit')"
                        @keydown.esc="cancelEdit"
                      />
                      <button
                        type="button"
                        class="pm-tag-new-btn"
                        :disabled="!editTagInput.trim()"
                        @click="commitNewTag('edit')"
                      >
                        加入
                      </button>
                    </div>
                    <div v-if="editTags.length" class="pm-tag-selected">
                      <span class="pm-tag-selected-label">已选</span>
                      <button
                        v-for="t in editTags"
                        :key="t"
                        type="button"
                        class="pm-tag-chip on"
                        :title="`移除「${t}」`"
                        @click="toggleTag('edit', t)"
                      >
                        {{ t }}<X :size="9" :stroke-width="2.6" aria-hidden="true" />
                      </button>
                    </div>
                  </div>
                  <div class="pm-form-actions">
                    <button class="ghost-btn" type="button" @click="cancelEdit">取消</button>
                    <button
                      class="pill-btn"
                      type="button"
                      :disabled="!canEditSave"
                      @click="saveEdit(s)"
                    >
                      保存
                    </button>
                  </div>
                </div>
              </template>

              <template v-else>
                <div class="pm-row-main">
                  <span class="pm-row-title" :title="s.title">{{ s.title }}</span>
                  <p class="pm-row-preview" :title="s.content">{{ s.content }}</p>
                  <div v-if="s.tags?.length" class="pm-row-tags">
                    <span v-for="t in s.tags" :key="t" class="pm-tag-chip static">{{ t }}</span>
                  </div>
                </div>
                <div class="pm-row-actions">
                  <button
                    class="icon-btn pm-action"
                    :class="{ active: s.is_pinned }"
                    :title="s.is_pinned ? '取消置顶' : '置顶'"
                    :aria-label="s.is_pinned ? '取消置顶' : '置顶'"
                    @click="togglePin(s)"
                  >
                    <Pin :size="14" :stroke-width="2" />
                  </button>
                  <button
                    class="icon-btn pm-action"
                    title="编辑"
                    aria-label="编辑"
                    @click="startEdit(s)"
                  >
                    <Pencil :size="14" :stroke-width="2" />
                  </button>
                  <button
                    class="icon-btn pm-action pm-danger"
                    title="删除"
                    aria-label="删除"
                    @click="remove(s)"
                  >
                    <Trash2 :size="14" :stroke-width="2" />
                  </button>
                </div>
              </template>
            </div>
          </div>

          <div v-else-if="!adding" class="pm-empty">
            <p v-if="tagFilter.length">没有符合所选标签的提示词</p>
            <p v-else>暂无提示词，点击左上角 ＋ 添加第一条</p>
          </div>
        </div>
      </div>
    </Transition>
  </Teleport>
</template>

<style scoped>
.pm-card {
  width: 600px;
  max-height: calc(100vh - 80px);
  display: flex;
  flex-direction: column;
  padding: 20px 24px;
}
.pm-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  margin-bottom: 12px;
}
.dialog-title {
  font-size: 1rem;
  font-weight: 600;
  color: var(--text-1);
}
.pm-head-title {
  display: flex;
  align-items: center;
  gap: 6px;
}
.pm-head-add {
  width: 26px;
  height: 26px;
}
.pm-head-add:hover {
  color: var(--brand-500);
}
.pm-form {
  display: flex;
  flex-direction: column;
  gap: 8px;
  width: 100%;
  margin-bottom: 12px;
}
.pm-textarea {
  width: 100%;
  border: 1px solid var(--border-soft);
  border-radius: var(--radius-md);
  background: var(--input-bg);
  color: var(--text-1);
  font-size: 0.8125rem;
  font-family: inherit;
  line-height: 1.6;
  padding: 9px 12px;
  outline: none;
  resize: vertical;
  transition: border-color 0.18s, box-shadow 0.18s, background 0.18s;
}
.pm-textarea:focus {
  border-color: var(--brand-500);
  box-shadow: var(--shadow-focus);
  background: color-mix(in srgb, var(--input-bg) 88%, #fff);
}
.pm-textarea::placeholder {
  color: var(--text-4);
}
.pm-form-actions {
  display: flex;
  justify-content: flex-end;
  gap: 10px;
}

/* ---- 类型标签 ---- */
/* 顶部「已有标签」筛选行：chip + 计数，多选 OR；没有标签时整行不渲染 */
.pm-tagbar {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
  padding: 0 0 10px;
  margin-bottom: 2px;
  border-bottom: 1px solid var(--border-soft);
}
.pm-tagbar-label {
  font-size: 0.68rem;
  font-weight: 700;
  color: var(--text-4);
}
.pm-tag-chip {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 2px 8px;
  font-size: 0.7rem;
  font-family: inherit;
  border: 1px solid var(--border-soft);
  border-radius: var(--radius-pill);
  background: var(--bg-card-soft);
  color: var(--text-3);
  cursor: pointer;
  transition: border-color 0.18s, color 0.18s, background 0.18s;
}
.pm-tag-chip:hover {
  border-color: var(--border-strong);
  color: var(--text-1);
}
.pm-tag-chip.on {
  border-color: var(--brand-500);
  background: var(--brand-50);
  color: var(--brand-500);
  font-weight: 600;
}
/* 列表行上的标签是纯展示（不响应点击）：样式同 chip 但去掉交互感 */
.pm-tag-chip.static {
  cursor: default;
  font-size: 0.65rem;
  padding: 1px 7px;
}
.pm-tag-chip.static:hover {
  border-color: var(--border-soft);
  color: var(--text-3);
}
.pm-tag-chip .cnt {
  font-size: 0.6rem;
  font-weight: 600;
  color: var(--text-4);
  background: var(--bg-page);
  border-radius: var(--radius-pill);
  padding: 1px 4px;
  line-height: 1;
}
.pm-tag-chip.on .cnt {
  color: var(--brand-500);
}
.pm-tag-clear {
  border: none;
  background: transparent;
  padding: 2px 6px;
  font-size: 0.7rem;
  color: var(--brand-500);
  border-radius: var(--radius-pill);
  cursor: pointer;
}
.pm-tag-clear:hover {
  background: var(--brand-50);
}
/* 表单里的标签选择器：已有标签 chips + 新建输入 + 已选区 */
.pm-tag-picker {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 8px 10px;
  border: 1px solid var(--border-soft);
  border-radius: var(--radius-md);
  background: var(--bg-card-soft);
}
.pm-tag-picker-chips {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 5px;
}
.pm-tag-new {
  display: flex;
  align-items: center;
  gap: 6px;
}
.pm-tag-new-input {
  flex: 1;
  min-width: 0;
  font-size: 0.75rem;
  padding: 5px 9px;
}
.pm-tag-new-btn {
  flex-shrink: 0;
  padding: 5px 11px;
  font-size: 0.72rem;
  border: 1px solid var(--border-soft);
  border-radius: var(--radius-md);
  background: var(--bg-card-solid);
  color: var(--text-2);
  cursor: pointer;
}
.pm-tag-new-btn:hover:not(:disabled) {
  border-color: var(--brand-500);
  color: var(--brand-500);
}
.pm-tag-new-btn:disabled {
  opacity: 0.45;
  cursor: default;
}
.pm-tag-selected {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 5px;
  padding-top: 6px;
  border-top: 1px dashed var(--border-soft);
}
.pm-tag-selected-label {
  font-size: 0.65rem;
  font-weight: 700;
  color: var(--text-4);
}
/* 列表行底部的标签行 */
.pm-row-tags {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 4px;
  margin-top: 4px;
}
.pm-list {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  margin: 0 -6px;
  padding: 0 6px;
}
.pm-row {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 10px;
  border-radius: var(--radius-md);
  transition: background 0.18s;
}
.pm-row:hover {
  background: var(--bg-card-soft);
}
.pm-row.editing {
  background: var(--bg-card-soft);
}
.pm-row-main {
  flex: 1;
  min-width: 0;
}
.pm-row-title {
  display: block;
  font-size: 0.8125rem;
  font-weight: 600;
  color: var(--text-1);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.pm-row-preview {
  margin: 2px 0 0;
  font-size: 0.75rem;
  line-height: 1.5;
  color: var(--text-3);
  display: -webkit-box;
  -webkit-line-clamp: 2;
  -webkit-box-orient: vertical;
  overflow: hidden;
}
.pm-row-actions {
  display: flex;
  align-items: center;
  gap: 2px;
  flex-shrink: 0;
}
.pm-action.active {
  color: var(--brand-500);
  background: var(--brand-50);
}
.pm-action.pm-danger:hover {
  background: var(--c-red-soft);
  color: var(--c-red-ink);
}
.pm-empty {
  flex: 1;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 32px 16px;
  text-align: center;
  font-size: 0.8125rem;
  color: var(--text-3);
}
.pm-empty p {
  margin: 0;
}

.mask-enter-active,
.mask-leave-active {
  transition: opacity 0.18s ease-out;
}
.mask-enter-from,
.mask-leave-to {
  opacity: 0;
}
</style>
