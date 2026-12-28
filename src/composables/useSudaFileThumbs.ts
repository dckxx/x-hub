// 速达「文件」卡片的预览缩略图（issue #63）。
//
// 图片来源：后端 `file_thumbnail` 命令（Windows Shell 内容缩略图 + 磁盘缓存）。
// 只有卡片进入可视区才请求（IntersectionObserver，提前 120px 预热）——「文件」页可能有
// 成百上千个文件，进页就全量生成会把 Shell 缩略图处理器与磁盘打满。
// 失败 / Shell 没有缩略图（txt、cfg 等）→ 不缓存 URL，卡片回退扩展名或类型图标。
import { nextTick, onBeforeUnmount, onMounted, onUpdated, ref, watch, type ComputedRef, type Ref } from 'vue'
import { convertFileSrc } from '@tauri-apps/api/core'
import { isTauri, tauriApi, type Resource } from '../api/tauri'

/** 向 Shell 要内容缩略图的文件类型：图片（缩略图） / 视频（封面）。文档不在此列——
 *  它们没有可靠缩略图，卡片直接显示扩展名徽标（TXT/XML/CFG…）而不是白等一次 Shell 调用。 */
const THUMBNAIL_EXT_RE =
  /\.(png|jpe?g|webp|bmp|gif|tiff?|ico|avif|heic|mp4|m4v|mov|mkv|avi|wmv|webm|mpg|mpeg|flv|ts|3gp)$/i

/** 该资源是否值得要缩略图：仅文件、未自选图标（自选图标优先），且是图片 / 视频。 */
export function canPreviewFileThumb(r: Resource): boolean {
  if (r.kind !== 'file' || r.icon) return false
  return THUMBNAIL_EXT_RE.test(r.target)
}

interface ThumbEntry {
  /** 记录请求时的 target：资源改了路径，旧图不再算数（会重新请求） */
  target: string
  url: string
}

/**
 * @param rootRef 速达根元素（只扫它内部带 data-file-thumb-id 的卡片）
 * @param resources 当前展示的资源（过滤切换后不再对旧卡片发起请求）
 */
export function useSudaFileThumbs(
  rootRef: Ref<HTMLElement | null>,
  resources: Ref<Resource[]> | ComputedRef<Resource[]>,
) {
  const loaded = ref(new Map<number, ThumbEntry>())
  // 以下两个只用于防重复请求，不参与渲染
  const pending = new Set<string>()
  const failed = new Set<string>()
  const keyOf = (r: Resource) => `${r.id}\u0000${r.target}`

  /** 模板用：命中（且 target 未变）才返回 URL，否则回退类型图标 */
  function thumbUrlOf(r: Resource): string {
    const hit = loaded.value.get(r.id)
    return hit && hit.target === r.target ? hit.url : ''
  }

  async function load(r: Resource) {
    if (!isTauri() || !canPreviewFileThumb(r)) return
    const key = keyOf(r)
    if (pending.has(key) || failed.has(key)) return
    // 注意：这里**不要**在「loaded 已有同 target」时提前返回。节点被重新观察（切筛选/
    // 切视图回来、或资源 target 被改）时要重新问一次后端——后端按 mtime+size 的缓存键
    // 会告诉我们文件内容是否已变（变了返回新图；没变是缓存命中，开销很小）。
    pending.add(key)
    try {
      const local = await tauriApi.fileThumbnail(r.target)
      if (local) {
        // 新 Map：Vue 才能感知到新增的条目（Map 原地 set 不会触发依赖）
        const m = new Map(loaded.value)
        m.set(r.id, { target: r.target, url: convertFileSrc(local) })
        loaded.value = m
      } else {
        failed.add(key)
      }
    } catch {
      failed.add(key)
    } finally {
      pending.delete(key)
    }
  }

  /** 图片解码失败（缓存文件丢了 / asset 被拒）→ 清掉 URL 回退图标，别反复请求 */
  function onThumbError(r: Resource) {
    const m = new Map(loaded.value)
    if (m.delete(r.id)) loaded.value = m
    failed.add(keyOf(r))
  }

  let observer: IntersectionObserver | null = null
  // 已挂过观察器的节点 + 当时观测的 key（id+target）：同一节点不再重复挂；但资源 target
  // 被改成另一张图 / 另一个视频时 key 变化 → 重新观察 → 重新向后端要缩略图（之前用
  // 只记 Element 的 WeakSet 会把这种情况永远挡掉，旧缩略图/类型图标不回新）。
  const seenNodeKeys = new WeakMap<Element, string>()

  function observe() {
    if (!observer) return
    const root = rootRef.value
    if (!root) return
    // 重渲染后 DOM 节点可能换了（分区 / 平铺切换、过滤切页）：只对新节点挂观察器。
    // 同 id 的已加载 / 已失败卡片由 load() 的防重复集合挡掉，不会重复发 IPC。
    root.querySelectorAll<HTMLElement>('[data-file-thumb-id]').forEach((el) => {
      const r = resources.value.find((x) => x.id === Number(el.dataset.fileThumbId))
      if (!r) return
      const key = keyOf(r)
      if (seenNodeKeys.get(el) === key) return
      seenNodeKeys.set(el, key)
      observer?.observe(el)
    })
  }

  onMounted(() => {
    if (typeof IntersectionObserver === 'undefined') return
    observer = new IntersectionObserver(
      (entries) => {
        for (const e of entries) {
          if (!e.isIntersecting) continue
          const el = e.target as HTMLElement
          observer?.unobserve(el)
          const id = Number(el.dataset.fileThumbId)
          const r = resources.value.find((x) => x.id === id)
          if (r) void load(r)
        }
      },
      // 提前 120px 预热：滚到卡片前缩略图就在加载，避免空白闪一下
      { rootMargin: '120px 0px' },
    )
    void nextTick(observe)
  })

  // 资源列表 / 过滤变化后卡片节点会重渲染：等 DOM 更新完把新节点挂上观察器
  watch(resources, () => void nextTick(observe), { flush: 'post' })
  // 分区 / 平铺切换、缩放等只改 DOM 结构不改 resources 的场景
  onUpdated(observe)

  onBeforeUnmount(() => {
    observer?.disconnect()
    observer = null
  })

  return { thumbUrlOf, onThumbError }
}
