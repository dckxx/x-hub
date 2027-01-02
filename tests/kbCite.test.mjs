/**
 * 知识库引用 token 的单测：抽取 id（保序去重）、替换成可点 chip、标题 HTML 转义。
 * 跑：node --test tests/kbCite.test.mjs
 */
import test from 'node:test'
import assert from 'node:assert/strict'
import { extractKbCitationIds, replaceKbCitations } from '../src/utils/kbCite.ts'

test('提取引用 id：保序、去重、忽略畸形 token', () => {
  const text = '结论一[[kb:12|文档甲 · 第 1 页]]。再引用[[kb:9|文档乙 · 2.4 定价]]，同段又提[[kb:12|排重]]，坏[[kb:abc|x]]/[[kb:7]]。'
  assert.deepEqual(extractKbCitationIds(text), [12, 9])
})

test('替换引用 token 为可点 button（class / data-kb-chunk / title）', () => {
  const html = '<p>年付为主推[[kb:3612|2026 产品定价 · 第 3 页 · 2.4 定价结论]]。</p>'
  const out = replaceKbCitations(html)
  assert.match(out, /<button type="button" class="kb-cite" data-kb-chunk="3612" title="打开原文并定位到片段">2026 产品定价 · 第 3 页 · 2\.4 定价结论<\/button>/)
  assert.ok(!out.includes('[[kb:'))
})

test('引用标题中的 HTML 会被转义（防注入）', () => {
  const html = '<p>[[kb:1|<img src=x onerror=alert(1)> & "引号"]]</p>'
  const out = replaceKbCitations(html)
  assert.ok(!out.includes('<img'), '不能生成真实 img 标签')
  assert.ok(out.includes('&lt;img src=x onerror=alert(1)&gt;'))
  assert.ok(out.includes('&amp; &quot;引号&quot;'))
})

test('普通文字与数字方括号不被误替换', () => {
  const html = '<p>参见 [kb:12] 与 [[kb:x|y]] 都不是合法引用 token</p>'
  assert.equal(replaceKbCitations(html), html)
})

test('已转义的标题不会双重转义（marked 渲染后的管线）', () => {
  // marked 会把标题里的 & 与 < > 转成实体，替换时先解码再转义一次
  const html = '<p>[[kb:12|R&amp;D &lt;v2&gt;]]</p>'
  const out = replaceKbCitations(html)
  assert.ok(out.includes('>R&amp;D &lt;v2&gt;</button>'), out)
  assert.ok(!out.includes('&amp;amp;'), out)
})

test('越界或非安全整数 id 不生成按钮', () => {
  const html = '<p>[[kb:99999999999999999999|x]]</p>'
  assert.equal(replaceKbCitations(html), html)
})
