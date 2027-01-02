/**
 * 待办导出纯函数层（src/utils/todoExport.ts）单测：Markdown 组装 + Excel 表格行扁平化，
 * 外加 todoSchedule.exportMonthKeyOf（导出弹窗「年月」归档键）。
 * 直接以 node:test + 原生类型剥离加载 TS 源码（模块零依赖）：
 *   node --test tests/todoExport.test.mjs
 */
import test from 'node:test'
import assert from 'node:assert/strict'
import { buildTodosMarkdown, buildTodosSheetRows, TODO_SHEET_COLUMNS } from '../src/utils/todoExport.ts'
import { exportMonthKeyOf } from '../src/utils/todoSchedule.ts'

const META = { scope: '本周', time: '2026年11月7日 14:30', filters: ['未完成', '标签：工作'] }

test('整份结构：H1 范围 + meta 引用行 + 分组 H2（带条数）+ 复选框清单', () => {
  const md = buildTodosMarkdown(META, [
    {
      label: '置顶',
      items: [
        {
          title: '交付季度报告',
          done: false,
          badges: ['截止 2026年11月7日 18:00', '紧急'],
          tagNames: ['工作'],
          children: [
            { title: '收集数据', done: false, badges: [], tagNames: [], children: [] },
            { title: '画图表', done: true, badges: ['已完成 2026年11月6日 21:00'], tagNames: [], children: [] },
          ],
        },
      ],
    },
    {
      label: '逾期',
      items: [
        { title: '回复客户邮件', done: false, badges: ['截止 2026年11月5日 14:00'], tagNames: ['工作', '重要客户'], children: [] },
      ],
    },
  ])
  assert.equal(
    md,
    [
      '# 待办导出 · 本周',
      '',
      '> 2026年11月7日 14:30 导出 · 未完成 · 标签：工作 · 共 2 条',
      '',
      '## 置顶（1 条）',
      '',
      '- [ ] 交付季度报告（截止 2026年11月7日 18:00 · 紧急） #工作',
      '  - [ ] 收集数据',
      '  - [x] 画图表（已完成 2026年11月6日 21:00）',
      '',
      '## 逾期（1 条）',
      '',
      '- [ ] 回复客户邮件（截止 2026年11月5日 14:00） #工作 #重要客户',
      '',
    ].join('\n'),
  )
})

test('已完成条目打 [x]，无徽标无标签时不输出圆括号与井号', () => {
  const md = buildTodosMarkdown(META, [
    { label: '无日期', items: [{ title: '随手记一笔', done: true, badges: [], tagNames: [], children: [] }] },
  ])
  const line = md.split('\n').find((l) => l.startsWith('- ['))
  assert.equal(line, '- [x] 随手记一笔')
})

test('只有标签没有徽标时：标题后直接跟 #标签（无空括号）', () => {
  const md = buildTodosMarkdown(META, [
    { label: '今天', items: [{ title: '买咖啡豆', done: false, badges: [], tagNames: ['生活'], children: [] }] },
  ])
  assert.ok(md.includes('- [ ] 买咖啡豆 #生活\n'))
})

test('描述逐行缩进承接，且与条目头之间空一行', () => {
  const md = buildTodosMarkdown(META, [
    {
      label: '今天',
      items: [
        {
          title: '写周报',
          done: false,
          badges: [],
          tagNames: [],
          children: [],
          description: '第一段要点\n第二行',
        },
      ],
    },
  ])
  assert.ok(md.includes('- [ ] 写周报\n\n  第一段要点\n  第二行\n'))
})

test('filters 为空时引用行没有多余的「 · 」', () => {
  const md = buildTodosMarkdown({ scope: '全部', time: '2026年11月7日 10:00', filters: [] }, [])
  assert.equal(
    md,
    '# 待办导出 · 全部\n\n> 2026年11月7日 10:00 导出 · 共 0 条\n\n（当前筛选下没有待办）\n',
  )
})

test('空分组不输出 H2（视图层已过滤空组，这里兜底）', () => {
  const md = buildTodosMarkdown(META, [{ label: '本周', items: [] }])
  assert.ok(!md.includes('## 本周'))
  assert.ok(md.includes('（当前筛选下没有待办）'))
})

// ---- Excel 表格行（buildTodosSheetRows）----

test('表格行：cells 与表头列对齐，子待办紧随父行、depth +1、分组沿用父、父待办列写父标题', () => {
  const rows = buildTodosSheetRows([
    {
      label: '置顶',
      items: [
        {
          title: '交付季度报告',
          done: false,
          badges: [],
          tagNames: ['工作', '重要客户'],
          children: [
            { title: '收集数据', done: false, badges: [], tagNames: [], children: [] },
            {
              title: '画图表',
              done: true,
              badges: [],
              tagNames: [],
              children: [],
              completedAt: '2026年11月6日 21:00',
            },
          ],
          createdAt: '2026年11月1日 09:00',
          dueAt: '2026年11月7日 18:00',
          quadrant: '重要紧急',
          repeat: '每天',
          description: '第一段\n第二行',
        },
      ],
    },
    { label: '无日期', items: [{ title: '随手记一笔', done: true, badges: [], tagNames: [], children: [] }] },
  ])
  // 数据行不含表头（表头由 Excel 层从 TODO_SHEET_COLUMNS 写入），每行 cells 与列定义等长
  assert.equal(rows.length, 4)
  for (const r of rows) assert.equal(r.cells.length, TODO_SHEET_COLUMNS.length)
  const rowOf = (title) => rows.find((r) => r.cells[2] === title)
  assert.deepEqual(rowOf('交付季度报告'), {
    depth: 0,
    cells: [
      '未完成',
      '置顶',
      '交付季度报告',
      '顶级',
      '',
      '工作、重要客户',
      '2026年11月1日 09:00',
      '2026年11月7日 18:00',
      '',
      '重要紧急',
      '每天',
      '第一段\n第二行',
    ],
  })
  // 子待办：层级写「子待办」、父待办列写父标题、depth = 1（Excel 层据此做标题缩进）
  const child = rowOf('画图表')
  assert.equal(child.depth, 1)
  assert.equal(child.cells[0], '已完成')
  assert.equal(child.cells[1], '置顶')
  assert.equal(child.cells[3], '子待办')
  assert.equal(child.cells[4], '交付季度报告')
  assert.equal(child.cells[8], '2026年11月6日 21:00')
  // 缺失信息留空串（Excel 筛选器里归「空白」），顶级待办的父待办列也为空
  assert.deepEqual(rowOf('随手记一笔'), {
    depth: 0,
    cells: ['已完成', '无日期', '随手记一笔', '顶级', '', '', '', '', '', '', '', ''],
  })
  // 行序 = 阅读顺序：父 → 其子待办 → 下一组
  assert.deepEqual(
    rows.map((r) => r.cells[2]),
    ['交付季度报告', '收集数据', '画图表', '随手记一笔'],
  )
})

test('表格行：无条目时为空数组', () => {
  assert.deepEqual(buildTodosSheetRows([]), [])
})

// ---- 导出弹窗「年月」归档键（todoSchedule.exportMonthKeyOf）----

test('exportMonthKeyOf：未完成按截止（无截止按创建）、已完成按完成时间；月份补零', () => {
  const due = new Date(2026, 10, 7, 18).getTime() // 本地 11 月 7 日
  assert.equal(exportMonthKeyOf({ done: false, due_at: due, created_at: '2026-01-01 00:00:00', completed_at: null }), '2026-11')
  assert.equal(exportMonthKeyOf({ done: false, due_at: null, created_at: '2026-09-15 00:00:00', completed_at: null }), '2026-09')
  // 已完成：完成时间优先于截止（「导出 10 月做完的事」）
  assert.equal(exportMonthKeyOf({ done: true, due_at: due, created_at: '2026-01-01 00:00:00', completed_at: '2026-10-20 12:00:00' }), '2026-10')
  // 完成时间缺失（旧数据）回退时间锚
  assert.equal(exportMonthKeyOf({ done: true, due_at: due, created_at: '2026-01-01 00:00:00', completed_at: null }), '2026-11')
  // 两个时间都解析不了 → null（只在「全部时间」下出现，不编造归档）
  assert.equal(exportMonthKeyOf({ done: false, due_at: null, created_at: '', completed_at: null }), null)
})

test('exportMonthKeyOf 时区回归：后端 UTC 串按本地时区归月，跨月边界在东八区/美东各自正确', () => {
  const prevTz = process.env.TZ
  try {
    const t = { done: true, due_at: null, created_at: '', completed_at: '2026-10-31 16:30:00' }
    process.env.TZ = 'Asia/Shanghai' // = 东八区 11-01 00:30 → 11 月
    assert.equal(exportMonthKeyOf(t), '2026-11')
    process.env.TZ = 'America/New_York' // = 美东 10-31 12:30 → 10 月
    assert.equal(exportMonthKeyOf(t), '2026-10')
  } finally {
    if (prevTz === undefined) delete process.env.TZ
    else process.env.TZ = prevTz
  }
})
