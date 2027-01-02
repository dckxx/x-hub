<script setup lang="ts">
import { inject, onMounted, ref } from 'vue'
import { Brain, ChevronDown, Copy, ExternalLink, Eye, EyeOff, FlaskConical, ListPlus, Pencil, Plus, Trash2, X } from '@lucide/vue'
import { isPlatformModel, isTauri, tauriApi, type ChatModelConfig, type ProviderPreset } from '../api/tauri'
import { useStore } from '../stores/workbench'
import AppSelect from './AppSelect.vue'

const showToast = inject<(msg: string) => void>('showToast', () => {})
const store = useStore()

// ---- 供应商编辑态（一个供应商 = 一个 base_url + 共享 API Key + 多个模型） ----
interface ProviderEdit {
  key: string
  providerName: string
  baseUrl: string
  apiKey: string
  hasApiKey: boolean
  models: ChatModelConfig[]
  expanded: boolean
  fetched: string[]
  selected: Set<string>
  /** 手动添加模型输入框的草稿（与在线拉取并存，见 addManualModel） */
  manualModel: string
  busy: boolean
  msg: string
  savedKey: string
  keyVisible: boolean
  editingKey: boolean
  /** 点选预设带出的「获取 Key」指引页（空 = 不显示入口；手动填写的供应商没有） */
  keyGuide: string
}

const providers = ref<ProviderEdit[]>([])
const loading = ref(false)
const saving = ref(false)

// ---- 模型高级设置（思考模式 / 附加请求体 JSON）----
const thinkingOptions = [
  { value: '', label: '默认（不传）', group: '' },
  { value: 'off', label: '关闭', group: '' },
  { value: 'low', label: '低', group: '' },
  { value: 'medium', label: '中', group: '' },
  { value: 'high', label: '高', group: '' },
]
const advOpen = ref(false)
const advModel = ref<ChatModelConfig | null>(null)
const advThinking = ref('')
const advExtra = ref('')
const advContextWindow = ref('')

/** 按模型名自动分类：rerank / embedding（bge、gte、m3e、jina、e5、embed…）/ 其余聊天 */
function classifyModelType(id: string): 'chat' | 'embedding' | 'rerank' {
  const s = id.toLowerCase()
  if (s.includes('rerank')) return 'rerank'
  if (/(embed|bge|gte|m3e|jina|e5|text-embedding)/.test(s)) return 'embedding'
  return 'chat'
}
function modelTypeLabel(m: ChatModelConfig): string {
  const t = (m.model_type || 'chat').trim()
  return t === 'embedding' ? '向量' : t === 'rerank' ? '重排' : '聊天'
}

function thinkingTitle(m: ChatModelConfig): string {
  const map: Record<string, string> = { '': '默认', off: '关闭', low: '低', medium: '中', high: '高' }
  const t = (m.thinking_mode ?? '').trim()
  return `模型设置（思考模式：${map[t] ?? t}${m.extra_body ? ' · 附加请求体已设置' : ''}${m.context_window_tokens ? ` · 窗口 ${m.context_window_tokens} tokens` : ''}）`
}
function openModelAdv(m: ChatModelConfig) {
  advModel.value = m
  advThinking.value = (m.thinking_mode ?? '').trim()
  advExtra.value = (m.extra_body ?? '').trim()
  advContextWindow.value = m.context_window_tokens ? String(m.context_window_tokens) : ''
  advOpen.value = true
}
function saveAdvModel() {
  const m = advModel.value
  if (!m) return
  const raw = advExtra.value.trim()
  if (raw) {
    try {
      const v = JSON.parse(raw)
      if (typeof v !== 'object' || v === null || Array.isArray(v)) {
        showToast('附加请求体必须是 JSON 对象（例如 {"enable_thinking": true}）')
        return
      }
    } catch {
      showToast('附加请求体不是合法 JSON')
      return
    }
  }
  m.thinking_mode = advThinking.value
  m.extra_body = raw
  m.context_window_tokens = Math.max(0, Math.floor(Number(advContextWindow.value) || 0))
  advOpen.value = false
  showToast('已写入模型配置，点击「保存配置」后生效')
}

// ---- 平台条目（prop 回传）----
// 平台额度的开关与逻辑在设置页 AiPanel.vue 的「额度」子项里；这里只经 prop 拿到当前平台
// 条目，供 collectAll 整体保存时原样带回（平台条目不渲染成卡片，漏掉 = 悄悄关掉平台额度）。
// 条目按 `platform:<模型名>` 存（后端靠前缀识别，见 chat.rs::is_platform_model），Key 是
// 占位符，请求时由 Rust 换成账号 token（PLATFORM_KEY_SENTINEL）——绝不在此展示/复制。
const props = defineProps<{ platformModels?: ChatModelConfig[] }>()

function groupKey(m: ChatModelConfig): string {
  const name = (m.provider_name ?? '').trim()
  const base = (m.base_url ?? '').trim()
  // 一个供应商 = 一个供应商名称 + 多个模型；分组以名称为准：
  // 多账号可能共用同一个 base_url，但供应商名称不同，必须各自成组
  return name || base
}

function toProvider(m: ChatModelConfig): ProviderEdit {
  return {
    key: groupKey(m),
    providerName: (m.provider_name ?? '').trim(),
    baseUrl: (m.base_url ?? '').trim(),
    apiKey: '',
    hasApiKey: m.has_api_key,
    models: [m],
    expanded: false,
    fetched: [],
    selected: new Set(),
    manualModel: '',
    busy: false,
    msg: '',
    savedKey: '',
    keyVisible: false,
    editingKey: false,
    keyGuide: '',
  }
}

/// 拉取模型配置并重建供应商卡片列表。
///
/// `silent` = 后台回读（开关切换 / 保存配置之后）：**不进 loading 态**，否则模板会把整块
/// 卡片列表换成「加载中…」再换回来 —— 用户看到的就是开关点下去时界面闪一下。
/// 首次挂载与显式 reload 才走 loading（那时列表本来就还没内容，占位是诚实的）。
async function loadProviders(opts: { silent?: boolean } = {}) {
  if (!isTauri()) return
  if (!opts.silent) loading.value = true
  try {
    const list = await tauriApi.getChatModels()
    // 平台条目不渲染成供应商卡片（开关在设置页「额度」子项），按自备供应商分组
    const prev = new Map(providers.value.map((p) => [p.key, p]))
    const map = new Map<string, ProviderEdit>()
    for (const m of list) {
      if (isPlatformModel(m)) continue
      const p = toProvider(m)
      if (map.has(p.key)) {
        map.get(p.key)!.models.push(m)
      } else {
        map.set(p.key, p)
      }
    }
    // 重建卡片时继承已在界面上的展开态/勾选态：开关切换、保存配置都会回读一次，
    // 若每次回读都把卡片收回折叠态，用户会看到自己刚展开的卡片"自己关上了"
    providers.value = [...map.values()].map((p) => {
      const old = prev.get(p.key)
      if (!old) return p
      return {
        ...p,
        expanded: old.expanded,
        fetched: old.fetched,
        selected: old.selected,
        manualModel: old.manualModel,
        msg: old.msg,
        savedKey: old.savedKey,
        keyVisible: old.keyVisible,
      }
    })
    // 回读后：已保存 Key 但还没读到明文（savedKey 空）的展开卡片，补拉一次钥匙串 Key 供脱敏展示
    for (const p of providers.value) {
      if (p.expanded && p.hasApiKey && !p.savedKey) void loadSavedKey(p)
    }
  } catch (e) {
    showToast(`加载失败：${String(e)}`)
  } finally {
    if (!opts.silent) loading.value = false
  }
}

function addProvider() {
  providers.value.push({
    key: 'p' + Date.now(),
    providerName: '',
    baseUrl: '',
    apiKey: '',
    hasApiKey: false,
    models: [],
    expanded: true,
    fetched: [],
    selected: new Set(),
    manualModel: '',
    busy: false,
    msg: '',
    savedKey: '',
    keyVisible: false,
    editingKey: false,
    keyGuide: '',
  })
}

/** 点选预设：填名称/地址 + 带出 Key 指引，备注就地展示（#t47）。只填空卡片，不覆盖已填内容 */
function applyPreset(p: ProviderEdit, preset: ProviderPreset) {
  p.providerName = preset.name
  p.baseUrl = preset.baseUrl
  p.keyGuide = preset.keyGuideUrl
  p.msg = preset.note
  syncProviderFields(p)
}

function removeProvider(index: number) {
  providers.value.splice(index, 1)
}

function expand(p: ProviderEdit) {
  p.expanded = !p.expanded
  if (p.expanded && p.models.length > 0 && !p.hasApiKey) {
    p.hasApiKey = p.models.some((m) => m.has_api_key)
  }
  if (p.expanded && p.hasApiKey && !p.savedKey) {
    void loadSavedKey(p)
  }
}

// 拉取已保存的 API Key（脱敏展示/查看/复制用；真实 Key 存钥匙串，仅本机读取）
async function loadSavedKey(p: ProviderEdit) {
  if (!isTauri()) return
  const id = p.models.find((m) => m.has_api_key)?.id ?? p.models[0]?.id
  if (!id) return
  try {
    p.savedKey = await tauriApi.getChatApiKey(id)
  } catch {
    p.savedKey = ''
  }
}

// 中间脱敏：保留首 4 尾 4 字符，中间以星号掩盖
function maskKey(k: string): string {
  if (!k) return '未读取到 Key'
  if (k.length <= 8) return '•'.repeat(k.length)
  return k.slice(0, 4) + '•'.repeat(k.length - 8) + k.slice(-4)
}

// 复制文本（剪贴板 API 不可用时回退隐藏 textarea + execCommand）
async function copyText(text: string, okMsg: string): Promise<void> {
  if (!text) {
    showToast('当前没有可复制的内容')
    return
  }
  try {
    await navigator.clipboard.writeText(text)
    showToast(okMsg)
    return
  } catch {
    // 继续尝试 execCommand 回退
  }
  const ta = document.createElement('textarea')
  ta.value = text
  ta.style.position = 'fixed'
  ta.style.opacity = '0'
  document.body.appendChild(ta)
  ta.select()
  let ok = false
  try {
    ok = document.execCommand('copy')
  } catch {
    ok = false
  }
  document.body.removeChild(ta)
  showToast(ok ? okMsg : '复制失败')
}

// 复制当前 Key
function copyKey(p: ProviderEdit) {
  const k = p.apiKey.trim() || p.savedKey
  void copyText(k, 'API Key 已复制')
}

// 复制模型名称（tag 形式展示）
function copyModelName(m: ChatModelConfig) {
  void copyText(m.model || m.name, '模型名称已复制')
}

// 更换 Key 输入失焦时：未输入内容则回到脱敏展示
function finishKeyEdit(p: ProviderEdit) {
  if (p.hasApiKey && !p.apiKey.trim()) {
    p.editingKey = false
  }
}

// 编辑供应商字段时，同步到该供应商下的所有模型（模型共享 base_url / provider_name）
function syncProviderFields(p: ProviderEdit) {
  for (const m of p.models) {
    m.provider_name = p.providerName.trim()
    m.base_url = p.baseUrl.trim()
  }
}

// 供应商上填写的 API Key：保存时写入该供应商所有模型
function applyKey(p: ProviderEdit) {
  const k = p.apiKey.trim()
  if (!k) return
  for (const m of p.models) {
    m.api_key = k
    m.has_api_key = true
  }
}

// 连通性测试：只验证 URL + Key 能否连通
async function testProvider(p: ProviderEdit) {
  if (!isTauri() || p.busy) return
  const baseUrl = p.baseUrl.trim()
  if (!baseUrl) {
    p.msg = '请先填写 Base URL'
    return
  }
  p.busy = true
  p.msg = ''
  try {
    // 修改已有供应商时：优先用已保存 Key 的模型 id（不依赖 p.hasApiKey——旧条目可能没回填该标记）
    const keyId = p.apiKey.trim() ? undefined : (p.models.find((m) => m.has_api_key)?.id ?? p.models[0]?.id)
    await tauriApi.fetchChatProviderModels(baseUrl, p.apiKey.trim(), keyId)
    p.msg = '连通正常'
  } catch (e) {
    p.msg = `连接失败：${String(e)}`
  } finally {
    p.busy = false
  }
}

// 获取模型列表：拉取供应商可用模型，勾选后加入当前配置
async function fetchModels(p: ProviderEdit) {
  if (!isTauri() || p.busy) return
  const baseUrl = p.baseUrl.trim()
  if (!baseUrl) {
    p.msg = '请先填写 Base URL'
    return
  }
  p.busy = true
  p.msg = ''
  try {
    const keyId = p.apiKey.trim() ? undefined : (p.models.find((m) => m.has_api_key)?.id ?? p.models[0]?.id)
    const ids = await tauriApi.fetchChatProviderModels(baseUrl, p.apiKey.trim(), keyId)
    p.fetched = ids
    p.selected = new Set()
    if (ids.length === 0) p.msg = '未获取到可用模型'
    else p.msg = `获取到 ${ids.length} 个模型，勾选后点击「添加」`
  } catch (e) {
    p.msg = `获取失败：${String(e)}`
  } finally {
    p.busy = false
  }
}

function toggleFetched(p: ProviderEdit, id: string) {
  if (p.selected.has(id)) p.selected.delete(id)
  else p.selected.add(id)
}

// 把勾选的模型加入当前供应商（供应商名称不能为空，否则无法保存）
function addSelected(p: ProviderEdit) {
  const name = p.providerName.trim()
  if (!name) {
    p.msg = '请先填写供应商名称，再添加模型'
    return
  }
  const ids = p.fetched.filter((id) => p.selected.has(id))
  if (ids.length === 0) return
  for (const id of ids) {
    const already = p.models.some((m) => m.model === id)
    if (already) continue
    p.models.push({
      id: 'm' + Date.now() + '-' + Math.random().toString(36).slice(2, 6),
      name: id,
      provider_name: name,
      base_url: p.baseUrl.trim(),
      model: id,
      api_key: '',
      is_default: false,
      has_api_key: p.hasApiKey,
      supports_vision: false,
      model_type: classifyModelType(id),
    })
  }
  if (p.models.length === 1) p.models[0].is_default = true
  p.fetched = []
  p.selected = new Set()
  p.msg = `已添加 ${ids.length} 个模型`
}

// 手动添加模型：不少 OpenAI 兼容中转不实现 /models 接口或返回空列表，在线拉取
// 一个模型都拿不到、原来就没有任何添加入口。这里直接按模型名加入当前供应商，
// 与「获取模型」在线拉取并存（勾选流程照旧可用）。
function addManualModel(p: ProviderEdit) {
  const id = p.manualModel.trim()
  if (!id) {
    p.msg = '请输入模型名称'
    return
  }
  const name = p.providerName.trim()
  if (!name) {
    p.msg = '请先填写供应商名称，再添加模型'
    return
  }
  if (p.models.some((m) => m.model === id)) {
    p.msg = `模型「${id}」已在列表中`
    p.manualModel = ''
    return
  }
  p.models.push({
    id: 'm' + Date.now() + '-' + Math.random().toString(36).slice(2, 6),
    name: id,
    provider_name: name,
    base_url: p.baseUrl.trim(),
    model: id,
    api_key: '',
    is_default: false,
    has_api_key: p.hasApiKey,
    supports_vision: false,
    model_type: classifyModelType(id),
  })
  if (p.models.length === 1) p.models[0].is_default = true
  p.manualModel = ''
  p.msg = `已添加模型「${id}」`
}

function removeModel(p: ProviderEdit, id: string) {
  const i = p.models.findIndex((m) => m.id === id)
  if (i >= 0) {
    p.models.splice(i, 1)
    if (p.models.length > 0 && !p.models.some((m) => m.is_default)) p.models[0].is_default = true
  }
}

function collectAll(): ChatModelConfig[] {
  const out: ChatModelConfig[] = []
  for (const p of providers.value) {
    applyKey(p)
    out.push(...p.models)
  }
  // 平台条目不在 providers 里（开关在设置页「额度」子项，条目经 prop 传入），但必须原样带回：
  // saveAll 是整体覆盖写配置，漏掉它等于把用户开着的平台额度悄悄关掉
  out.push(...(props.platformModels ?? []))
  // 全局默认归一
  const hasDefault = out.some((m) => m.is_default)
  if (!hasDefault && out.length > 0) out[0].is_default = true
  return out
}

async function saveAll() {
  if (!isTauri() || saving.value) return
  // ① 每张供应商卡片都必须至少有一个模型。
  // 关键：以前这类「填了名称/地址却忘了点获取模型」的卡片会被**静默丢弃**——
  // 保存提示成功，实际什么都没配上；用户以为配好了，回到对话里却还是没模型可选。
  for (const p of providers.value) {
    if (p.models.length === 0) {
      const label = p.providerName.trim() || p.baseUrl.trim() || '未命名供应商'
      showToast(`供应商「${label}」还没有模型：点「获取模型」在线拉取，或直接输入模型名手动添加；不要这个供应商就点右上角删除`)
      return
    }
  }
  // ② 供应商名称约束：不能为空、不能重复
  const seen = new Set<string>()
  for (const p of providers.value) {
    const n = p.providerName.trim()
    if (!n) {
      showToast('供应商名称不能为空，请先填写')
      return
    }
    if (seen.has(n)) {
      showToast(`供应商名称不能重复：${n}`)
      return
    }
    seen.add(n)
  }
  // ③ 一个模型都没有也不让保存（一张卡片都没有、平台额度也没开）：
  // 空配置会让 AI 对话里没有任何可选模型
  const all = collectAll()
  if (all.length === 0) {
    showToast('还没有可用的模型：点「获取模型」在线拉取，或直接输入模型名手动添加；也可开启上方的「x-hub 平台免费额度」')
    return
  }
  saving.value = true
  try {
    // 保存前把刚输入的 Key 记到 savedKey：回读重建后卡片直接脱敏展示
    // （否则 apiKey 被重建清空、savedKey 为空 → 显示「未读取到 Key」，看起来像 Key 丢了）
    for (const p of providers.value) {
      if (p.apiKey.trim()) p.savedKey = p.apiKey.trim()
    }
    const saved = await tauriApi.saveChatModels(all)
    // 同步进内存快照：后续任意 saveConfig 都带着最新模型，不会被旧快照覆盖
    store.setChatModels(saved)
    showToast('供应商配置已保存')
    // 同样走静默回读：保存后把卡片列表换成「加载中…」再换回来，是一次没必要的整块闪烁
    await loadProviders({ silent: true })
    // 保存成功后收起新增 / 修改过的供应商面板
    providers.value = providers.value.map((p) => ({ ...p, expanded: false }))
  } catch (e) {
    showToast(`保存失败：${String(e)}`)
  } finally {
    saving.value = false
  }
}

onMounted(() => {
  void loadProviders()
  void loadPresets()
})

defineExpose({ reload: () => void loadProviders() })

// ---- 供应商预设（#t47：后台可配；未登录/接口挂了回落内置清单，不阻塞配置） ----
const PRESET_FALLBACK: ProviderPreset[] = [
  { name: 'DeepSeek', baseUrl: 'https://api.deepseek.com/v1', keyGuideUrl: 'https://platform.deepseek.com/api_keys', note: '深度求索官方 API，性价比高' },
  { name: 'OpenAI', baseUrl: 'https://api.openai.com/v1', keyGuideUrl: 'https://platform.openai.com/api-keys', note: '' },
  { name: 'Moonshot 月之暗面', baseUrl: 'https://api.moonshot.cn/v1', keyGuideUrl: 'https://platform.moonshot.cn/console/api-keys', note: '' },
  { name: '阿里云百炼', baseUrl: 'https://dashscope.aliyuncs.com/compatible-mode/v1', keyGuideUrl: 'https://bailian.console.aliyun.com/?apiKey=1', note: '通义千问系列，国内直连' },
  { name: 'Ollama（本机）', baseUrl: 'http://localhost:11434/v1', keyGuideUrl: '', note: '本机模型，无需 API Key' },
]

const presets = ref<ProviderPreset[]>(PRESET_FALLBACK)

async function loadPresets() {
  if (!isTauri()) return
  try {
    const list = await tauriApi.platformProviderPresets()
    if (list.length) presets.value = list
  } catch {
    // 未登录 / 网络失败：保持内置清单，不打扰用户
  }
}

/// 「获取 Key」指引页走系统浏览器（设置页内嵌跳转没有必要，也更安全）
function openGuide(url: string) {
  if (!url) return
  void tauriApi.openExternal(url).catch(() => showToast('无法打开浏览器，请手动复制链接'))
}
</script>

<template>
  <div class="ai-providers">
    <p class="ai-intro">配置 OpenAI 兼容的模型供应商（如 DeepSeek、OpenAI、Ollama）。填好 Base URL 与 API Key 后，可测试连通、拉取可用模型并勾选添加。API Key 仅保存在系统钥匙串。</p>

    <!-- 只有「还没有内容」时才让占位顶掉列表：已有卡片时的刷新一律静默，避免整块闪一下 -->
    <div v-if="loading && providers.length === 0" class="ai-loading">加载中…</div>

    <template v-else>
      <!-- 供应商折叠卡片列表 -->
      <div v-for="(p, pi) in providers" :key="p.key + pi" class="prov-card" :class="{ open: p.expanded }">
        <!-- 折叠头部：列表式展示 -->
        <div class="prov-head" @click="expand(p)">
          <ChevronDown class="prov-chevron" :size="15" :class="{ on: p.expanded }" />
          <div class="prov-title">
            <span class="prov-name" :title="p.providerName || p.baseUrl || '未命名供应商'">{{ p.providerName || p.baseUrl || '未命名供应商' }}</span>
            <span class="prov-meta" :title="p.baseUrl || '未设置地址'">
              {{ p.baseUrl || '未设置地址' }}
              <template v-if="p.models.length"> · {{ p.models.length }} 个模型</template>
              <template v-if="p.models.find((m) => m.is_default)"> · 默认：{{ p.models.find((m) => m.is_default)?.name }}</template>
            </span>
          </div>
          <button class="ghost-btn prov-del" title="删除供应商" @click.stop="removeProvider(pi)">
            <Trash2 :size="13" />
          </button>
        </div>

        <!-- 展开体：编辑 + 获取模型 + 模型列表 -->
        <div v-if="p.expanded" class="prov-body">
          <!-- 供应商预设（#t47：后台可配；只对全新空卡片显示，不覆盖已填内容） -->
          <div v-if="!p.models.length && !p.baseUrl.trim()" class="preset-row">
            <span class="preset-label">快速填充</span>
            <button
              v-for="ps in presets"
              :key="ps.name"
              class="preset-chip"
              type="button"
              :title="ps.note || ps.baseUrl"
              @click="applyPreset(p, ps)"
            >
              {{ ps.name }}
            </button>
          </div>
          <div class="ai-field">
            <label class="ai-label">供应商名称</label>
            <input v-model="p.providerName" class="field-input" placeholder="如 DeepSeek" @input="syncProviderFields(p)" />
          </div>
          <div class="ai-field">
            <label class="ai-label">Base URL</label>
            <input v-model="p.baseUrl" class="field-input" placeholder="https://api.deepseek.com/v1" @input="syncProviderFields(p)" />
          </div>
          <div class="ai-field">
            <label class="ai-label">API Key</label>
            <div class="ai-key-row">
              <!-- 已保存 Key：脱敏展示 + 眼睛查看全部 + 复制 -->
              <template v-if="p.hasApiKey && !p.editingKey">
                <div class="key-display">
                  <span class="key-text" :title="p.keyVisible ? p.savedKey : '点击眼睛查看全部'">
                    {{ p.keyVisible ? p.savedKey : maskKey(p.savedKey) }}
                  </span>
                  <button
                    class="key-btn"
                    :title="p.keyVisible ? '隐藏' : '查看全部'"
                    @click="p.keyVisible = !p.keyVisible"
                  >
                    <EyeOff v-if="p.keyVisible" :size="13" />
                    <Eye v-else :size="13" />
                  </button>
                  <button class="key-btn" title="复制当前 Key" @click="copyKey(p)">
                    <Copy :size="13" />
                  </button>
                  <button class="key-btn" title="更换 Key" @click="p.editingKey = true">
                    <Pencil :size="13" />
                  </button>
                </div>
              </template>
              <!-- 输入新 Key -->
              <input
                v-else
                v-model="p.apiKey"
                class="field-input"
                :type="p.hasApiKey && !p.apiKey ? 'password' : 'text'"
                :placeholder="p.hasApiKey ? '输入新 Key 覆盖（留空不修改）' : 'sk-…'"
                autocomplete="off"
                @blur="finishKeyEdit(p)"
              />
              <button class="ghost-btn prov-test" :disabled="p.busy" @click="testProvider(p)">
                <FlaskConical :size="13" />
                {{ p.busy ? '测试中…' : '测试连通' }}
              </button>
              <button class="ghost-btn prov-fetch" :disabled="p.busy" @click="fetchModels(p)">
                <ListPlus :size="13" />
                {{ p.busy ? '获取中…' : '获取模型' }}
              </button>
            </div>
            <!-- 预设带出的「获取 Key」指引：走系统浏览器（#t47） -->
            <a v-if="p.keyGuide" class="key-guide" :href="p.keyGuide" @click.prevent="openGuide(p.keyGuide)">
              <ExternalLink :size="12" /> 获取 {{ p.providerName || '该平台' }} API Key
            </a>
          </div>

          <p v-if="p.msg" class="prov-msg" :class="{ ok: p.msg.startsWith('连通正常') || p.msg.startsWith('已添加') || p.msg.startsWith('获取到') }">{{ p.msg }}</p>

          <!-- 获取到的模型列表：勾选添加 -->
          <div v-if="p.fetched.length" class="fetch-list">
            <div class="fetch-head">可用模型（勾选要添加的）</div>
            <label v-for="id in p.fetched" :key="id" class="fetch-item">
              <input type="checkbox" :checked="p.selected.has(id)" @change="toggleFetched(p, id)" />
              <span class="fetch-id" :title="id">{{ id }}</span>
            </label>
            <button class="ghost-btn fetch-add" :disabled="p.selected.size === 0" @click="addSelected(p)">
              添加所选（{{ p.selected.size }}）
            </button>
          </div>

          <!-- 手动添加模型：中转不实现 /models 或返回空时，直接填模型名加入（回车或点按钮） -->
          <div class="manual-model-row">
            <input
              v-model="p.manualModel"
              class="field-input"
              placeholder="手动添加模型名（如 gpt-4o-mini），回车确认"
              aria-label="手动添加模型名"
              @keydown.enter.prevent="addManualModel(p)"
            />
            <button class="ghost-btn manual-add" :disabled="!p.manualModel.trim()" @click="addManualModel(p)">
              <Plus :size="13" />
              添加
            </button>
          </div>

          <!-- 当前供应商下已配置的模型：tag 形式并排展示，可复制名称/删除 -->
          <div class="models-block">
            <div class="models-head">已配置模型</div>
            <div v-if="p.models.length === 0" class="models-empty">暂无模型：点「获取模型」在线拉取，或在上方输入模型名手动添加</div>
            <div v-else class="model-tags">
              <span
                v-for="m in p.models"
                :key="m.id"
                class="model-tag"
                :class="{ on: m.is_default }"
                :title="`${m.name}${m.is_default ? '（默认）' : ''}`"
              >
                <span class="model-tag-name" :title="m.name">{{ m.name }}</span>
                <span v-if="(m.model_type || 'chat') !== 'chat'" class="model-tag-type">{{ modelTypeLabel(m) }}</span>
                <button
                  class="model-tag-btn eye"
                  :class="{ on: !!m.supports_vision }"
                  :title="m.supports_vision ? '已开启图片支持（识图模型），点击关闭' : '开启图片支持：识图模型收到图片附件时才会放行'"
                  :aria-pressed="!!m.supports_vision"
                  @click="m.supports_vision = !m.supports_vision"
                >
                  <Eye :size="11" />
                </button>
                <button
                  v-if="(m.model_type || 'chat') === 'chat'"
                  class="model-tag-btn"
                  :class="{ on: !!(m.thinking_mode || m.extra_body) }"
                  :title="thinkingTitle(m)"
                  aria-label="模型设置（思考模式 / 附加请求体）"
                  @click="openModelAdv(m)"
                >
                  <Brain :size="11" />
                </button>
                <button class="model-tag-btn" title="复制模型名称" @click="copyModelName(m)">
                  <Copy :size="11" />
                </button>
                <button class="model-tag-btn del" title="移除模型" @click="removeModel(p, m.id)">
                  <X :size="11" />
                </button>
              </span>
            </div>
          </div>
        </div>
      </div>

      <div class="ai-actions">
        <button class="ghost-btn" @click="addProvider">
          <Plus :size="13" /> 添加供应商
        </button>
        <button class="ghost-btn ai-save-btn" :disabled="saving" @click="saveAll">
          {{ saving ? '保存中…' : '保存配置' }}
        </button>
      </div>
    </template>

    <!-- 模型高级设置弹层：思考模式 + 附加请求体 JSON（仅自备模型生效） -->
    <Teleport to="body">
      <div v-if="advOpen" class="modal-mask" data-floating-surface @click.self="advOpen = false">
        <div class="modal-card ai-model-dialog" role="dialog" aria-modal="true" aria-label="模型设置">
          <div class="ai-model-head">
            <span class="ai-model-title">模型设置 · {{ advModel?.name }}</span>
            <button class="ai-model-x" type="button" aria-label="关闭" @click="advOpen = false">
              <X :size="14" />
            </button>
          </div>
          <div class="ai-model-body">
            <div class="ai-model-field">
              <span class="ai-model-label">思考模式</span>
              <AppSelect
                fit-options
                class="ai-model-select"
                :model-value="advThinking"
                :options="thinkingOptions"
                aria-label="思考模式"
                @update:model-value="(v: string) => (advThinking = v)"
              />
              <span class="ai-model-hint">
                默认 = 不传推理参数（保持模型自身默认）；关闭 = reasoning_effort: "none"；低 / 中 / 高 = reasoning_effort 强度。
              </span>
            </div>
            <div class="ai-model-field">
              <span class="ai-model-label">上下文窗口（tokens）</span>
              <input
                v-model="advContextWindow"
                class="ai-model-input"
                type="number"
                min="0"
                step="1000"
                placeholder="如 128000；留空 / 0 = 使用全局压缩阈值"
              />
              <span class="ai-model-hint">
                按模型真实窗口填写（如 128k 模型填 128000）。填写后自动压缩阈值 = min(窗口 × 0.9, 窗口 − 32768) tokens × 2 字符/token（约 2 字符/token 估算；小于 32k 的窗口按 0.9 × 窗口）；不填则用设置里的全局字符阈值。
              </span>
            </div>
            <div class="ai-model-field">
              <span class="ai-model-label">附加请求体 JSON（高级）</span>
              <textarea
                v-model="advExtra"
                class="ai-model-textarea"
                rows="5"
                spellcheck="false"
                placeholder='例如 {"enable_thinking": true} 或 {"thinking": {"type": "enabled"}}'
              ></textarea>
              <span class="ai-model-hint">
                仅自备模型生效；必须是 JSON 对象，会合并进 /chat/completions 请求体（model / messages / stream / stream_options 不可覆盖），留空 = 不发送。
              </span>
            </div>
          </div>
          <div class="ai-model-foot">
            <button class="ghost-btn" type="button" @click="advOpen = false">取消</button>
            <button class="ghost-btn ai-model-save" type="button" @click="saveAdvModel">确定</button>
          </div>
        </div>
      </div>
    </Teleport>
  </div>
</template>

<style scoped>
/* ---- Agent 权限与个性化样式（#t47）已随设置项迁往 AiPanel「助手」子项 ---- */

/* ---- 供应商预设 chips（#t47） ---- */
.preset-row {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
  margin-bottom: 12px;
}
.preset-label {
  font-size: 0.75rem;
  color: var(--text-3);
}
.preset-chip {
  padding: 3px 10px;
  font-size: 0.75rem;
  border: 1px solid var(--border-soft);
  border-radius: 999px;
  background: var(--bg-card);
  color: var(--text-2);
  cursor: pointer;
  transition: border-color 0.15s ease, color 0.15s ease;
}
.preset-chip:hover {
  border-color: color-mix(in srgb, var(--brand-500) 45%, transparent);
  color: var(--text-1);
}

/* 预设带出的「获取 Key」指引链接（系统浏览器打开） */
.key-guide {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  margin-top: 6px;
  font-size: 0.75rem;
  color: var(--brand-500);
  text-decoration: none;
}
.key-guide:hover {
  text-decoration: underline;
}

.ai-intro {
  margin: 0 0 var(--space-4);
  font-size: 0.78125rem;
  line-height: 1.6;
  color: var(--text-3);
}
.ai-loading {
  padding: 18px 0;
  font-size: 0.8125rem;
  color: var(--text-3);
}

/* ---- 供应商卡片 ---- */
.prov-card {
  border: 1px solid var(--border-soft);
  border-radius: var(--radius-lg);
  background: var(--bg-card-soft);
  overflow: hidden;
}
.prov-card + .prov-card {
  margin-top: 12px;
}
.prov-card.open {
  border-color: color-mix(in srgb, var(--brand-500) 30%, transparent);
}
.prov-head {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 12px 14px;
  cursor: pointer;
  user-select: none;
}
.prov-chevron {
  flex-shrink: 0;
  color: var(--text-3);
  transition: transform 0.18s ease-out;
}
.prov-chevron.on {
  transform: rotate(180deg);
}
.prov-title {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 3px;
}
.prov-name {
  font-size: 0.875rem;
  font-weight: 700;
  color: var(--text-1);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.prov-meta {
  font-size: 0.75rem;
  color: var(--text-3);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.prov-del {
  flex-shrink: 0;
  padding: 5px 10px;
  font-size: 0.75rem;
}
.prov-del:hover {
  background: var(--c-red-soft);
  color: var(--c-red-ink);
  border-color: var(--c-red-soft);
}

.prov-body {
  padding: 0 14px 14px;
  display: flex;
  flex-direction: column;
  gap: 12px;
  border-top: 1px solid var(--border-soft);
  padding-top: 12px;
}
.ai-field {
  display: flex;
  flex-direction: column;
  gap: 5px;
}
.ai-label {
  font-size: 0.75rem;
  font-weight: 600;
  color: var(--text-3);
}
.ai-key-row {
  display: flex;
  align-items: center;
  gap: 8px;
}
.ai-key-row .field-input {
  flex: 1;
}
.key-display {
  flex: 1;
  min-width: 0;
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 7px 10px;
  background: var(--input-bg);
  border: 1px solid var(--border-soft);
  border-radius: var(--radius-sm);
}
.key-text {
  flex: 1;
  min-width: 0;
  font-size: 0.78125rem;
  color: var(--text-2);
  font-family: var(--font-mono, ui-monospace, 'Cascadia Code', Consolas, monospace);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.key-btn {
  flex-shrink: 0;
  width: 24px;
  height: 24px;
  border: none;
  background: transparent;
  border-radius: 5px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  color: var(--text-3);
  cursor: pointer;
}
.key-btn:hover {
  background: var(--bg-card-soft);
  color: var(--text-1);
}
.prov-test {
  flex-shrink: 0;
  padding: 8px 12px;
  font-size: 0.75rem;
}
.prov-fetch {
  flex-shrink: 0;
  padding: 8px 12px;
  font-size: 0.75rem;
  background: var(--brand-50);
  color: var(--brand-500);
  border-color: color-mix(in srgb, var(--brand-500) 35%, transparent);
}
.prov-fetch:hover {
  background: var(--brand-500);
  color: var(--text-on-accent);
  border-color: var(--brand-500);
}
/* 手动添加模型行：与 ai-key-row 同款 flex 布局 */
.manual-model-row {
  display: flex;
  align-items: center;
  gap: 8px;
  margin-bottom: 10px;
}
.manual-model-row .field-input {
  flex: 1;
}
.manual-add {
  flex-shrink: 0;
  padding: 8px 12px;
  font-size: 0.75rem;
  background: var(--brand-50);
  color: var(--brand-500);
  border-color: color-mix(in srgb, var(--brand-500) 35%, transparent);
}
.manual-add:hover:not(:disabled) {
  background: var(--brand-500);
  color: var(--text-on-accent);
  border-color: var(--brand-500);
}
.prov-msg {
  margin: 0;
  font-size: 0.75rem;
  color: var(--c-red-ink);
}
.prov-msg.ok {
  color: var(--c-green-ink);
}

/* ---- 获取模型列表 ---- */
.fetch-list {
  border: 1px dashed var(--border-strong);
  border-radius: var(--radius-md);
  padding: 10px;
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.fetch-head,
.models-head {
  font-size: 0.75rem;
  font-weight: 700;
  color: var(--text-2);
}
.fetch-item {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 0.8125rem;
  color: var(--text-1);
  cursor: pointer;
}
.fetch-item input[type='checkbox'] {
  accent-color: var(--brand-500);
}
.fetch-id {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.fetch-add {
  align-self: flex-start;
  padding: 5px 12px;
  font-size: 0.75rem;
}

/* ---- 已配置模型：tag 并排展示 ---- */
.models-block {
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.models-empty {
  font-size: 0.75rem;
  color: var(--text-3);
}
.model-tags {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
}
.model-tag {
  display: inline-flex;
  align-items: center;
  gap: 2px;
  max-width: 100%;
  padding: 3px 4px 3px 10px;
  font-size: 0.75rem;
  color: var(--brand-500);
  background: var(--brand-50);
  border: 1px solid color-mix(in srgb, var(--brand-500) 45%, transparent);
  border-radius: var(--radius-pill);
  box-shadow: 0 1px 2px rgba(0, 0, 0, 0.04);
}
.model-tag-name {
  max-width: 180px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-weight: 600;
}
.model-tag-btn {
  width: 20px;
  height: 20px;
  flex-shrink: 0;
  border: none;
  background: transparent;
  border-radius: 50%;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  color: var(--text-3);
  cursor: pointer;
}
.model-tag-btn:hover {
  background: var(--bg-card-soft);
  color: var(--text-1);
}
.model-tag-btn.del:hover {
  background: var(--c-red-soft);
  color: var(--c-red-ink);
}
/* 「支持图片」开关（ADR 0018）：开启时眼睛常亮品牌色，一眼看出哪些模型能识图 */
.model-tag-btn.eye.on {
  color: var(--brand-500);
}
.model-tag-btn.eye.on:hover {
  background: var(--brand-50);
}
/* 模型高级设置（思考模式 / 附加请求体）按钮：已设置时高亮 */
.model-tag-btn.on {
  color: var(--brand-500);
}
.model-tag-btn.on:hover {
  background: var(--brand-50);
}
.model-tag-type {
  flex: none;
  padding: 0 4px;
  border-radius: 999px;
  background: var(--bg-card-soft);
  color: var(--text-3);
  font-size: 10px;
  line-height: 1.5;
}

/* ---- 模型高级设置弹层（思考模式 / 附加请求体 JSON） ---- */
.ai-model-dialog {
  width: 520px;
  max-width: calc(100vw - 48px);
  padding: 18px 20px;
}
.ai-model-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  margin-bottom: 12px;
}
.ai-model-title {
  font-size: 0.875rem;
  font-weight: 650;
  color: var(--text-1);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.ai-model-x {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 24px;
  height: 24px;
  flex: none;
  border: none;
  border-radius: var(--radius-sm);
  background: transparent;
  color: var(--text-3);
  cursor: pointer;
}
.ai-model-x:hover {
  background: var(--bg-card-soft);
  color: var(--text-1);
}
.ai-model-body {
  display: flex;
  flex-direction: column;
  gap: 14px;
}
.ai-model-field {
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.ai-model-label {
  font-size: 0.75rem;
  font-weight: 600;
  color: var(--text-2);
}
.ai-model-field :deep(.ai-model-select) {
  min-height: 30px;
  padding: 4px 8px;
  font-size: 0.78rem;
}
.ai-model-textarea {
  width: 100%;
  resize: vertical;
  min-height: 96px;
  padding: 8px 10px;
  border: 1px solid var(--border-soft);
  border-radius: var(--radius-sm);
  background: var(--input-bg);
  color: var(--text-1);
  font-size: 0.75rem;
  font-family: var(--font-mono, ui-monospace, Consolas, monospace);
  line-height: 1.5;
  outline: none;
}
.ai-model-input {
  width: 100%;
  padding: 7px 10px;
  border: 1px solid var(--border-soft);
  border-radius: var(--radius-sm);
  background: var(--input-bg);
  color: var(--text-1);
  font-size: 0.78rem;
  font-family: inherit;
  outline: none;
}
.ai-model-input:focus {
  border-color: var(--brand-500);
  box-shadow: 0 0 0 3px var(--brand-glow);
}
.ai-model-textarea:focus {
  border-color: var(--brand-500);
  box-shadow: 0 0 0 3px var(--brand-glow);
}
.ai-model-hint {
  font-size: 0.6875rem;
  line-height: 1.5;
  color: var(--text-4);
}
.ai-model-foot {
  display: flex;
  justify-content: flex-end;
  gap: 8px;
  margin-top: 16px;
}
.ai-model-save {
  background: var(--brand-500);
  color: var(--text-on-accent);
  border-color: var(--brand-500);
}
.ai-model-save:hover {
  background: var(--brand-500);
  color: var(--text-on-accent);
}

/* ---- 底部操作 ---- */
.ai-actions {
  display: flex;
  align-items: center;
  gap: 10px;
  margin-top: 16px;
}
.ai-save-btn {
  background: var(--brand-500);
  color: var(--text-on-accent);
  border-color: var(--brand-500);
}
.ai-save-btn:hover {
  background: var(--brand-500);
  color: var(--text-on-accent);
  border-color: var(--brand-500);
}
.ai-save-btn:disabled {
  opacity: 0.55;
}
</style>
