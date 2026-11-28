// 盘点（方案 §2）：所有数字都从当前工作树量出来。
//
//   node scripts/inventory.mjs            打印 §2 用的汇总数字
//   node scripts/inventory.mjs --write    另外生成台账骨架；已有的台账不覆盖，加 --force 才覆盖
//   node scripts/inventory.mjs --merge-contract
//                                         场景里用到、dom-contract.json 里还没有的条目追加进去（新补一份场景以后跑），
//                                         已有的条目连同 done 不动；追加了哪些打印出来，手工补进 dom-contract.md
//
// 台账写在 specs/048-deploy-dash-vue/：function-map.md、test-ledger.md、state-map.md、dom-contract.md，
// 以及给 verify-dom-contract.mjs 用的 scripts/dom-contract.json。
import fs from 'node:fs';
import path from 'node:path';
import { WEB_VUE, SPEC_DIR, REPO, isCallable } from './lib/legacy.mjs';
import { survey } from './lib/survey.mjs';

const args = new Set(process.argv.slice(2));
const S = survey();
const { decls, files, callables, manifest, domainOf, scale, perFile, fnTotal, lnTotal, unit, contract, storage, timers, counters, refCount } = S;
const ASSERT_CN = { keep: '照搬', sig: '改签名', rewrite: '改写', text: '文本' };
const FN_CN = { keep: '照搬', sig: '改签名', rewrite: '重写' };
const REASON_CN = { eff: '碰 DOM、存储或网络', html: '拼 HTML', state: '读写顶层状态', env: '读环境值' };
const code = (s) => '`' + s + '`';
const cell = (s) => String(s).split('|').join('\\|').split('\n').join(' ');
const pad = (s, n) => String(s).padStart(n);

// ── 打印汇总 ──
const out = [];
const p = (...a) => out.push(a.join(' '));
p('== 规模 ==');
p(`JS 分片 ${scale.fragments} 个，${scale.jsLines} 行；a-head.html ${scale.headLines} 行，a2-extra.css ${scale.cssLines} 行，b-body.html ${scale.bodyLines} 行`);
p(`dashboard.html ${scale.dashboardLines} 行，${scale.dashboardBytes} 字节`);
p(`顶层函数（含类）${scale.functions} 个；let ${scale.lets} 个，const ${scale.consts} 个（其中当可变状态用的 ${scale.mutableConsts} 个）`);
p(`元素 id ${scale.ids} 个；内联事件：标记里 ${scale.inlineHandlersBody} 处，脚本生成的 ${scale.inlineHandlersJs} 处；视图 ${scale.views} 个，弹窗 ${scale.modals} 个`);
p(`await api( ${scale.awaitApi} 处；innerHTML= ${scale.innerHtml} 处；setHtml( ${scale.setHtml} 处；esc( ${scale.escCalls} 处；switchEpoch ${scale.switchEpoch} 次`);
p('');
p('== 函数三分类 ==');
p('分片                       行数  函数  照搬 改签名  重写');
for (const r of perFile) p(r.file.padEnd(24), pad(r.lines, 6), pad(r.n, 5), pad(r.keep, 5), pad(r.sig, 5), pad(r.rewrite, 5));
p('合计'.padEnd(22), pad(scale.jsLines, 6), pad(callables.length, 5), pad(fnTotal.keep, 5), pad(fnTotal.sig, 5), pad(fnTotal.rewrite, 5));
p(`按函数体行数：照搬 ${lnTotal.keep}，改签名 ${lnTotal.sig}，重写 ${lnTotal.rewrite}`);
p(`domain 清单：${domainOf.size} 个名字，分在 ${Object.keys(manifest.files).length} 个文件（` + Object.entries(manifest.files).map(([f, s]) => f + ' ' + s.names.length).join('，') + '）');
if (S.legacy.unknownGlobals.size) p('没归类的全局名（按重写算）：' + [...S.legacy.unknownGlobals.keys()].join(' '));
p('');
p('== 单测 ==');
p(`web-unit.js ${scale.unitLines} 行；运行时断言 ${unit.records.length} 条，失败 ${unit.failed} 条，退出码 ${unit.exitCode}`);
p(`照搬 ${unit.total.keep}，改签名 ${unit.total.sig}，改写 ${unit.total.rewrite}，文本 ${unit.total.text}；其中按前一条归类的 ${unit.inherited} 条`);
p('里程碑   分段                  改签名  改写  文本');
for (const m of ['M1', 'M2', 'M3', 'M4', 'M5', 'M2–M4', '—']) {
  const s = unit.byMilestone[m];
  if (s) p(m.padEnd(8), s.sections.join('、').padEnd(22), pad(s.sig, 5), pad(s.rewrite, 5), pad(s.text, 5), m === '—' ? `（这几段只有照搬类，共 ${s.keep} 条）` : '');
}
p('');
p('== 走查契约 ==');
p(`场景 ${contract.files.length} 份共 ${contract.totalSteps} 步（` + Object.entries(contract.steps).map(([f, n]) => f + ' ' + n).join('，') + `），其中执行 JS 的 ${contract.jsSteps} 步`);
p(`id ${contract.ids.size} 个；data-* ${contract.dataAttrs.size} 个；类名 ${contract.classes.size} 个；全局名 ${contract.globals.size} 个`);
p('全局名：' + [...contract.globals].sort((a, b) => b[1] - a[1]).map(([n, c]) => `${n}(${c})`).join(' '));
p('运行时才有或备选的 id：' + [...contract.runtimeIds].sort().join(' '));
p('');
p('== 浏览器存储 ==');
for (const e of storage) p(e.store.padEnd(15), e.key.padEnd(34), [...e.ops].join('/'));
p('');
p(`== 定时器调用点 ${timers.length} 处（其中 setInterval ${timers.filter((t) => t.kind === 'setInterval').length} 处） ==`);
p('纪元与序号计数器：' + counters.join(' '));
console.log(out.join('\n'));

if (args.has('--merge-contract')) {
  const jf = path.join(WEB_VUE, 'scripts', 'dom-contract.json');
  const cur = JSON.parse(fs.readFileSync(jf, 'utf8'));
  const byName = (k) => (a, b) => (a[k] < b[k] ? -1 : a[k] > b[k] ? 1 : 0);
  const added = [];
  const addAll = (key, kind, names, make) => {
    const have = new Set(cur[key].map((e) => e.id || e.name));
    for (const n of names) {
      if (have.has(n)) continue;
      const e = make(n);
      cur[key].push(e);
      added.push({ key, name: n, milestone: e.milestone || '', files: [...(contract.where.get(kind + ' ' + n) || [])].join('、') });
    }
  };
  addAll('ids', 'id', [...contract.ids].sort(), (id) => {
    const m = contract.idMilestone(id);
    return { id, milestone: m !== 'M?' ? m : contract.firstMilestone('id', id), done: false };
  });
  addAll('dataAttrs', 'data', [...contract.dataAttrs].sort(), (name) => ({ name, done: false }));
  addAll('classes', 'class', [...contract.classes].sort(), (name) => ({ name, done: false }));
  addAll('globals', 'global', [...contract.globals].sort((a, b) => b[1] - a[1]).map(([n]) => n), (name) => ({
    name, kind: isCallable(decls.get(name)) ? 'function' : decls.get(name).kind, uses: contract.globals.get(name), done: false
  }));
  cur.ids.sort(byName('id'));
  cur.dataAttrs.sort(byName('name'));
  cur.classes.sort(byName('name'));
  fs.writeFileSync(jf, JSON.stringify(cur, null, 2) + '\n');
  console.log('');
  console.log(`== dom-contract.json 追加 ${added.length} 条 ==`);
  for (const a of added) console.log([a.key, a.name, a.milestone, a.files].filter(Boolean).join('  '));
  process.exit(0);
}
if (!args.has('--write')) process.exit(0);

// ── 生成台账骨架 ──
const stamp = '由 ' + code('web-vue/scripts/inventory.mjs --write') + ' 生成骨架，之后手工维护。重新生成会覆盖手工填的内容，所以默认不覆盖已有文件。';
function emit(file, lines) {
  const rel = path.relative(REPO, file).split(path.sep).join('/');
  if (fs.existsSync(file) && !args.has('--force')) { console.log('已存在，跳过：' + rel); return; }
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, lines.join('\n').trimEnd() + '\n');
  console.log('已写入：' + rel);
}

// function-map.md
{
  const L = [
    '# 函数去向表（Spec 048）', '', stamp, '',
    `旧面板 ${callables.length} 个顶层函数（含 1 个类）：照搬 ${fnTotal.keep} 个，改签名 ${fnTotal.sig} 个，重写 ${fnTotal.rewrite} 个。分类口径见 plan.md §2.2。`, '',
    '- **照搬**：已经在 ' + code('web-vue/src/domain/') + '，由同步检查保证和旧分片逐字节一致。',
    '- **改签名**：轮到所属里程碑时，把读到的状态或环境值改成入参后写进 ' + code('domain/') + '，在「去向」里填新签名。',
    '- **重写**：由 store、组件或模板取代，在「去向」里填接替它的文件和名字。', '',
    '「原因」一栏里，前面没有「经由调用」的是函数自己直接做的事，带「经由调用」的是它调用的函数带来的。', ''
  ];
  for (const f of files) {
    const list = callables.filter((d) => d.file === f.file);
    if (!list.length) continue;
    L.push(`## ${f.file}（${list.length} 个）`, '', '| 名字 | 行 | 行数 | 分类 | 原因 | 去向 |', '|---|---:|---:|---|---|---|');
    for (const d of list) {
      const direct = [...d.direct].filter((r) => REASON_CN[r]).map((r) => REASON_CN[r]);
      const via = [...d.reasons].filter((r) => REASON_CN[r] && !d.direct.has(r)).map((r) => REASON_CN[r]);
      const why = [direct.join('、'), via.length ? '经由调用：' + via.join('、') : ''].filter(Boolean).join('；');
      const dest = d.group === 'keep' ? code('domain/' + (domainOf.get(d.name) || '?')) : '';
      L.push(`| ${code(d.name)} | ${d.line} | ${d.lines} | ${FN_CN[d.group]} | ${why} | ${dest} |`);
    }
    L.push('');
  }
  emit(path.join(SPEC_DIR, 'function-map.md'), L);
}

// test-ledger.md
{
  const L = [
    '# 单测迁移台账（Spec 048）', '', stamp, '',
    code('tests/web-unit.js') + ` 运行时共 ${unit.records.length} 条断言：照搬 ${unit.total.keep} 条，改签名 ${unit.total.sig} 条，改写 ${unit.total.rewrite} 条，文本 ${unit.total.text} 条。处置规则见 plan.md §4.2。`, '',
    '- **类别**按这条断言实际调用到的旧函数来定。只调用照搬类的算「照搬」；调用了改签名类的算「改签名」；调用了重写类的算「改写」；没调用函数、查的是标记、样式、源码或文档文本的算「文本」。',
    '- 类别后面带 ' + code('*') + ' 的，是本身没调用函数、按前一条归类的，处置时核对一下。',
    '- **去向**：照搬类留在 ' + code('web-unit.js') + '；其余填新测试的文件和用例名，或者填删除理由。',
    '- **状态**：' + ['不动', '未处置', '已移植', '已删除'].map(code).join('、') + '。M6 的出口要求没有 ' + code('未处置') + '。', '',
    '## 汇总', '', '| 段 | 里程碑 | 照搬 | 改签名 | 改写 | 文本 | 小标题 |', '|---:|---|---:|---:|---:|---:|---|'
  ];
  const live = unit.sections.filter((s) => s.keep + s.sig + s.rewrite + s.text > 0);
  for (const s of live) L.push(`| ${s.i} | ${s.milestone} | ${s.keep} | ${s.sig} | ${s.rewrite} | ${s.text} | ${cell(s.title)} |`);
  L.push('');
  let no = 0;
  for (const s of live) {
    const rows = unit.records.filter((r) => r.section === s.i);
    L.push(`## 段 ${s.i}（${s.milestone}）${cell(s.title)}`, '', code('web-unit.js') + ` 第 ${s.line} 行起，${rows.length} 条。`, '', '| # | 断言 | 类别 | 涉及的非照搬函数 | 去向 | 状态 |', '|---:|---|---|---|---|---|');
    for (const r of rows) {
      no++;
      const bad = r.fns.filter((n) => decls.get(n) && decls.get(n).group !== 'keep');
      const fnsText = bad.slice(0, 3).map(code).join(' ') + (bad.length > 3 ? ` 等 ${bad.length} 个` : '');
      const keep = r.group === 'keep';
      L.push(`| ${no} | ${cell(r.name)} | ${ASSERT_CN[r.group]}${r.inherited ? '*' : ''} | ${fnsText} | ${keep ? '留在 ' + code('web-unit.js') : ''} | ${keep ? '不动' : '未处置'} |`);
    }
    L.push('');
  }
  emit(path.join(SPEC_DIR, 'test-ledger.md'), L);
}

// state-map.md
{
  const states = [...decls.values()].filter((d) => d.mutable);
  const L = [
    '# 状态去向表（Spec 048）', '', stamp, '',
    `旧面板的顶层可变状态共 ${states.length} 个：` + code('let') + ` ${scale.lets} 个，当容器或缓存用的 ` + code('const') + ` ${scale.mutableConsts} 个。每个都要在「去向」里填下面四种之一（plan.md §3.5）：`, '',
    '- ' + code('xxStore.字段') + '：进某个 store',
    '- ' + code('组件局部') + '：只有一个组件用',
    '- ' + code('模块私有') + '：只在一个模块内用，不需要响应式',
    '- ' + code('删除') + '：只为省 DOM 写入而存在的缓存等，新架构不需要', '',
    '「引用」是用到它的顶层函数个数。', ''
  ];
  for (const f of files) {
    const list = states.filter((d) => d.file === f.file);
    if (!list.length) continue;
    L.push(`## ${f.file}（${list.length} 个）`, '', '| 名字 | 行 | 声明 | 初值 | 引用 | 去向 | 说明 |', '|---|---:|---|---|---:|---|---|');
    for (const d of list) {
      const init = d.node ? f.src.slice(d.node.start, d.node.end).split(/\s+/).join(' ') : '';
      const shown = init.length > 44 ? init.slice(0, 44) + '…' : init;
      L.push(`| ${code(d.name)} | ${d.line} | ${d.kind} | ${shown ? code(cell(shown)) : ''} | ${refCount(d.name)} | | |`);
    }
    L.push('');
  }
  L.push(
    '## 纪元与序号计数器', '',
    '旧代码靠这些计数器丢弃迟到的响应。新代码按 plan.md §3.5 的规则 S1–S3 处理。这里逐个写明由哪种机制接替：' + code('fleetStore.epoch') + '、' + code('useLatest') + '，或者它其实是游标而不是守卫。', '',
    '| 名字 | 分片 | 引用 | 接替机制 |', '|---|---|---:|---|'
  );
  for (const n of counters) L.push(`| ${code(n)} | ${decls.get(n).file} | ${refCount(n)} | |`);
  L.push(
    '', '## 定时器调用点', '',
    '轮询和延时的周期、暂停条件要逐个照抄（规则 S5）。「接替」里填 ' + code('usePolling') + '、组件内的延时，或者删除。', '',
    '| 位置 | 所在函数 | 种类 | 调用 | 周期与暂停条件 | 接替 |', '|---|---|---|---|---|---|'
  );
  for (const t of timers) L.push(`| ${t.file}:${t.line} | ${code(t.fn)} | ${t.kind} | ${code(cell(t.text))} | | |`);
  L.push(
    '', '## 浏览器存储的键', '',
    '键名和值的格式不能变（页面契约 C7）。「值的格式」从旧代码抄出。', '',
    '| 存储 | 键 | 操作 | 位置 | 值的格式 | 接管的 store |', '|---|---|---|---|---|---|'
  );
  for (const e of storage) {
    const sites = e.sites.slice(0, 4).join(' ') + (e.sites.length > 4 ? ` 等 ${e.sites.length} 处` : '');
    L.push(`| ${e.store} | ${code(cell(e.key))} | ${[...e.ops].join('、')} | ${sites} | | |`);
  }
  emit(path.join(SPEC_DIR, 'state-map.md'), L);
}

// dom-contract.json 和 dom-contract.md
{
  const json = {
    note: '走查场景依赖的页面契约（plan.md §3.6）。done 由 verify-dom-contract.mjs --write 在里程碑出口标记；标记过的条目以后不允许再从源码里消失。',
    ids: [...contract.ids].sort().map((id) => ({ id, milestone: contract.idMilestone(id), done: false })),
    dataAttrs: [...contract.dataAttrs].sort().map((name) => ({ name, done: false })),
    classes: [...contract.classes].sort().map((name) => ({ name, done: false })),
    globals: [...contract.globals].sort((a, b) => b[1] - a[1]).map(([name, uses]) => ({ name, kind: isCallable(decls.get(name)) ? 'function' : decls.get(name).kind, uses, done: false }))
  };
  const jf = path.join(WEB_VUE, 'scripts', 'dom-contract.json');
  if (fs.existsSync(jf) && !args.has('--force')) console.log('已存在，跳过：tools/deploy-dash/web-vue/scripts/dom-contract.json');
  else { fs.writeFileSync(jf, JSON.stringify(json, null, 2) + '\n'); console.log('已写入：tools/deploy-dash/web-vue/scripts/dom-contract.json'); }

  const L = [
    '# 页面契约台账（Spec 048）', '', stamp, '',
    `走查场景（${contract.files.length} 份，${contract.totalSteps} 步）依赖的页面元素和全局名。规则见 plan.md §3.6 的 C1–C9。机器可读的名单在 ` + code('web-vue/scripts/dom-contract.json') + '，由 ' + code('verify-dom-contract.mjs') + ' 校验。', '',
    `## 元素 id（${json.ids.length} 个）`, '', '| id | 里程碑 | 所在组件 |', '|---|---|---|'
  ];
  for (const e of json.ids) L.push(`| ${code(e.id)} | ${e.milestone} | |`);
  L.push('', '场景的选择器里还出现了下面这些 id。它们不在旧的静态标记里，是运行时生成的，或者只是备选选择器。逐个确认后写明结论：', '', '| id | 结论 |', '|---|---|');
  for (const id of [...contract.runtimeIds].sort()) L.push(`| ${code(id)} | |`);
  L.push(
    '', `## data-* 属性（${json.dataAttrs.length} 个）`, '', json.dataAttrs.map((e) => code(e.name)).join('、'), '',
    `## 类名（${json.classes.length} 个）`, '', json.classes.map((e) => code(e.name)).join('、'), '',
    `## 全局名（${json.globals.length} 个）`, '', '只在 ' + code('src/compat/walkBridge.ts') + ' 里挂到 ' + code('window') + '。', '',
    '| 名字 | 旧代码里是 | 场景中用到 | 新代码转给谁 |', '|---|---|---:|---|'
  );
  for (const e of json.globals) L.push(`| ${code(e.name)} | ${e.kind === 'function' ? '函数' : e.kind + ' 变量'}（${decls.get(e.name).file}） | ${e.uses} | |`);
  L.push('', '## 豁免表', '', '旧页面有、新页面决定不保留的 id，在这里登记原因（契约 C1）。', '', '| id | 原因 | 登记于 |', '|---|---|---|');
  emit(path.join(SPEC_DIR, 'dom-contract.md'), L);
}
