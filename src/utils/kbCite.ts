/**
 * 知识库引用 chip 的纯函数口径（ChatPanel 与单测共用）：
 * token = `[[kb:123|文档标题 · 第 3 页 · 2.4 定价结论]]`
 * 注意替换发生在 DOMPurify **之后**：button 与 data-kb-chunk 是宿主自己生成的可信标签，
 * 标题逐个 HTML 转义，防止模型输出夹带标签/属性注入。
 */
export function escapeKbCiteTitle(text: string): string {
  return text
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;')
}

export function extractKbCitationIds(text: string): number[] {
  const ids: number[] = []
  const seen = new Set<number>()
  const re = /\[\[kb:(\d+)\|[^\]]+\]\]/g
  let m: RegExpExecArray | null
  while ((m = re.exec(text))) {
    const id = Number(m[1])
    if (Number.isSafeInteger(id) && id > 0 && !seen.has(id)) {
      seen.add(id)
      ids.push(id)
    }
  }
  return ids
}

/** marked 已经把标题里的字符转成 HTML 实体（如 & → &amp;），替换前先解码一次再重新转义，
 *  避免出现 R&amp;amp;D 这种双重转义 */
function decodeHtmlEntities(text: string): string {
  return text
    .replace(/&amp;/g, '&')
    .replace(/&lt;/g, '<')
    .replace(/&gt;/g, '>')
    .replace(/&quot;/g, '"')
    .replace(/&#39;/g, "'")
}

export function replaceKbCitations(sanitizedHtml: string): string {
  return sanitizedHtml.replace(/\[\[kb:(\d+)\|([^\]]+)\]\]/g, (_m, id: string, rawTitle: string) => {
    const num = Number(id)
    if (!Number.isSafeInteger(num) || num <= 0) return _m
    return `<button type="button" class="kb-cite" data-kb-chunk="${num}" title="打开原文并定位到片段">${escapeKbCiteTitle(decodeHtmlEntities(rawTitle))}</button>`
  })
}
