'use strict'
const $ = id => document.getElementById(id)
const types = ['EQUI', 'BOX', 'BRAN', 'CYLI', 'FRMW', 'ZONE']
const titles = ['设备', '长方体', '支路', '圆柱', '框架', '区域']
const stages = {scan:'清单已读取', copy_start:'开始复制', copy_saved:'副本已保存', copy_verified:'副本已验证', change_start:'开始修改', change_saved:'修改已保存', design_verified:'Design 已核对', blocked:'需复核'}
const token = location.hash.slice(1) || sessionStorage.getItem('site-key')
if (location.hash) {
  sessionStorage.setItem('site-key', token)
  history.replaceState(null, '', '/')
}
const selected = new Set()
const shortOps = {move:'移动',resize:'改尺寸',add:'新增',remove:'删除'}
const labels = {pending:'等待增量',reconciled:'三方一致',two_way:'两方一致 · 未重算',different:'有差异',incomplete:'证据不足',passed:'通过'}
let state, timer, sending = false, initiallyLoaded = false, jump = ''
const node = (tag, text, cls = '') => {
  const e = document.createElement(tag)
  e.textContent = text
  e.className = cls
  return e
}
const opt = (label, value) => new Option(label, value)
const label = s => s.name || '未命名 SITE'
function entry(title, sub) {
  const e = node('div',title)
  e.append(node('small',sub))
  return e
}
function row(parent, cells) {
  const tr = node('tr', '')
  for (const cell of cells) {
    const td = node('td','')
    if (cell instanceof Node) td.append(cell)
    else td.textContent = String(cell)
    tr.append(td)
  }
  parent.append(tr)
  return tr
}
function show(page) {
  for (const btn of document.querySelectorAll('nav button')) {
    const active = btn.dataset.page === page
    btn.classList.toggle('current', active)
    btn.setAttribute('aria-current', active ? 'page' : 'false')
    $(btn.dataset.page).hidden = !active
  }
}
function alertText(text, error = false) {
  $('alert').hidden = !text
  $('alert').textContent = text
  $('alert').classList.toggle('error', error)
}
async function request(data) {
  if (sending || (data && !state)) return
  clearTimeout(timer)
  sending = true
  try {
    const res = await fetch(data ? '/action' : '/state', {
      method:data ? 'POST' : 'GET',
      headers:{'X-Site-Session':token || '', 'Content-Type':'application/json'},
      body:data ? JSON.stringify({...data,revision:state.revision}) : undefined
    })
    const body = await res.json()
    if (!res.ok) {
      if (res.status === 409) timer = setTimeout(() => request(), 1500)
      throw new Error(body.error)
    }
    state = body
    render()
    if (state.busy) timer = setTimeout(() => request(), 1000)
    else if (state.verification && !state.pending && !state.error &&
             state.events.some(e=>e.stage==='design_verified' && (!e.result || e.result.status==='pending'))) {
      timer=setTimeout(()=>request({action:'refresh'}),5000)
    }
  } catch(e) {
    alertText(e.message + '。请刷新查看本机回执，勿重复提交。', true)
  } finally {
    sending = false
  }
}
function matches(s, text) {
  return [s.name, s.ref, s.db, label(s)].join(' ').toLowerCase().includes(text.trim().toLowerCase())
}
function filtered() {
  const type = $('type').value
  return state.sites.filter(s => matches(s, $('query').value) && (type === 'both'
    ? s.counts.EQUI && s.counts.BOX : !type || s.counts[type]))
}
function routeLabel(db) {
  if (state.route.dbs.includes(db)) return '已开启实时校核'
  if (state.route.mode === 'reports') return '离线核对，需提供本机增量报告'
  return '此库尚未连接实时校核，增量结果待核对'
}
function drawSelection() {
  $('chosen').textContent = selected.size
  const list = $('selection')
  list.replaceChildren()
  for (const site of state.sites.filter(s => selected.has(s.ref))) {
    const div = node('div','','line pick')
    const remove = node('button','移除','link')
    remove.onclick = () => {selected.delete(site.ref); drawSites()}
    div.append(entry(label(site), site.ref + ' · DB ' + site.db),remove)
    list.append(div)
  }
  if (!selected.size) list.append(node('div','勾选左侧 SITE，或按类型随机推荐。','empty'))
  $('clear').disabled = !selected.size
  const dest = state.targets.find(t => String(t.db) === $('dest').value)
  $('destInfo').textContent = dest ? 'WORLD  ' + dest.ref + ' · ' + routeLabel(dest.db) : '仅列出已登记、可写的现有库'
  $('preview').disabled = !selected.size || !dest || state.busy || state.blocked
}
function available(s) {
  return !s.copy && !state.copies.some(c=>c.source === s.ref)
}
function drawSites() {
  const sites = filtered()
  const table = $('sites')
  table.replaceChildren()
  for (const s of sites) {
    const input = node('input','')
    input.type = 'checkbox'
    input.setAttribute('aria-label','选择 ' + s.ref)
    input.checked = selected.has(s.ref)
    input.disabled = !available(s) || state.blocked || state.busy
    input.onchange = () => {
      if (input.checked) selected.add(s.ref)
      else selected.delete(s.ref)
      drawSelection()
    }
    const hint = s.copy ? ' · 副本' : !available(s) ? ' · 已复制' : ''
    const line = row(table,[input,entry(label(s), s.ref + hint),s.db,
      ...types.map(k => s.counts[k] || node('span','—','zero'))])
    if (input.disabled) line.className = 'disabled'
    line.onclick = e => {if (e.target !== input && !window.getSelection()?.toString()) input.click()}
  }
  if (!sites.length) row(table,[state.scanned ? '没有匹配的 SITE' : '请扫描现有 Design 库']).cells[0].colSpan = 9
  $('filtered').textContent = '显示 ' + sites.length + ' / ' + state.sites.length + ' 个 SITE · 当前可选 ' + sites.filter(available).length + ' 个 · ' + state.targets.length + ' 个目标库'
  $('random').disabled = state.busy || state.blocked || !sites.some(available)
  drawSelection()
}
function recommend() {
  const pool = filtered().filter(available)
  const count = Math.max(1,Math.min(99,Math.trunc(Number($('amount').value) || 1),pool.length))
  for (let j=pool.length-1;j>0;j--) {
    const k = Math.floor(Math.random()*(j+1))
    ;[pool[k],pool[j]] = [pool[j],pool[k]]
  }
  // Randomize ties while preferring objects that cover both executable scenario types.
  if (!$('type').value) {
    const score = s => Number(!!s.counts.EQUI) + Number(!!s.counts.BOX)
    pool.sort((a,b) => score(b)-score(a))
  }
  selected.clear()
  pool.slice(0,count).forEach(s=>selected.add(s.ref))
  drawSites()
}
function drawItems() {
  const ctx = state.copies.find(c => c.site.ref === $('copy').value)
  $('emptyCopies').hidden = !!ctx
  $('chooseCopy').hidden = !ctx
  $('suggest').disabled = true
  if (!ctx) return
  const op = $('op').value
  const items = ctx.members.filter(m => matches(m,$('member').value) && (!op || m.operations.includes(op)))
  const eligible = items.filter(m => m.operations.length)
  $('suggest').disabled = state.busy || state.blocked || !eligible.length
  $('suggest').onclick = () => {
    const choice = eligible[Math.floor(Math.random()*eligible.length)]
    const target = [...$('items').rows].find(row=>row.dataset.id === choice.ref)
    if (!target) return
    $('items').querySelector('.recommended')?.classList.remove('recommended')
    target.classList.add('recommended')
    target.scrollIntoView({block:'center', inline:'nearest'})
    target.querySelector('button')?.focus({preventScroll:true})
    $('memberNote').textContent = '推荐 ' + choice.ref + ' · ' + choice.reason + '。可预览操作，当前未写入。'
  }
  $('memberNote').textContent = '源 SITE ' + ctx.source + ' · 副本 ' + ctx.site.ref + ' · ' +
    '显示 ' + items.length + ' / ' + ctx.members.length + ' 个元件 · 可操作 ' + eligible.length + ' 个。仅可删除本轮新增的 BOX。'
  $('items').replaceChildren()
  for (const m of items) {
    const actions = node('div','','pair')
    for(const action of op ? [op] : m.operations) {
      const btn=node('button',op ? '预览操作' : shortOps[action])
      btn.disabled=state.blocked || state.busy
      btn.onclick=()=>request({action:'preview_change',copy:ctx.site.ref,member:m.ref,op:action})
      actions.append(btn)
    }
    if (!m.operations.length) actions.textContent=m.writable ? '仅对照' : '不可写'
    row($('items'),[m.kind,entry(m.name,m.ref),m.parent,m.value || '—',m.reason,actions]).dataset.id=m.ref
  }
  if (!items.length) row($('items'),['没有符合条件的可写元件，本场景未覆盖。']).cells[0].colSpan=6
}
function drawAudit() {
  const cases = state.events.filter(e => e.stage === 'design_verified')
  const results = cases.map(e=>e.result).filter(Boolean)
  $('refresh').disabled=state.busy || !state.verification || !cases.length || !!state.pending
  $('recover').hidden=!state.recoverable
  $('recover').disabled=state.busy
  $('download').disabled=state.busy || !state.events.length
  $('auditHint').textContent = !state.verification
    ? '当前项目未关联增量服务。Design 回读只验证操作已生效，增量结果待核对。'
    : '三方一致表示所选设备根的 Design、增量及独立重算相符。完整报告另计属性缺证，范围不含全库。'
  const cards = [
    ['Design 已核对', cases.length],
    ['设备根三方一致',results.filter(r=>r.status==='reconciled').length],
    ['已发现差异',results.filter(r=>r.status==='different').length],
    ['待核对或缺证',cases.length-results.filter(r=>['reconciled','different','two_way'].includes(r.status)).length]
  ]
  $('overview').replaceChildren(...cards.map(([title,n])=>{
    const card=node('div',title)
    card.append(node('strong',n))
    return card
  }))
  const missing = Object.keys(state.actions).filter(op=>!cases.some(e=>e.op===op))
  $('coverage').textContent = missing.length ? '未覆盖动作 · '+missing.map(op=>shortOps[op]).join('、') : '四项均已在 Design 执行'
  $('events').replaceChildren()
  const showAll=$('showAll').checked
  const rows=state.events.filter(ev=>showAll || ['blocked','design_verified','copy_verified'].includes(ev.stage))
  if (!rows.length) row($('events'),['还没有已核对的副本或操作，可勾选显示执行过程。']).cells[0].colSpan=6
  for (const ev of [...rows].reverse()) {
    const line = node('div',ev.reason || (ev.op ? state.actions[ev.op] : ev.name || '读取 ' + ev.total + ' 个 SITE'))
    if (ev.from_session != null) line.append(node('small','DB '+ev.db+' · '+ev.from_session+' → '+ev.to_session))
    if (ev.delta) line.append(node('div','RVM 变化 '+ev.delta.changed+' · 未变 '+ev.delta.protected+' · 联动几何 '+ev.delta.moved_geometry))
    if (ev.previous || ev.current) line.append(node('small',(ev.previous || '—')+' → '+(ev.current || '—')))
    if (ev.stage==='copy_verified') line.append(node('small','副本已回读 · '+ev.count+' 个候选元件'))
    const more=node('details','')
    more.append(node('summary','查看回执'))
    const r = ev.result
    for(const [key,val] of [['操作对象',ev.member],['新增对象',ev.created],['执行记录',ev.receipt],['操作前 RVM',ev.baseline?.receipt],['操作后 RVM',ev.exported?.receipt],['源站复核',ev.source_check?.receipt],['校核任务',r?.job],['报告摘要',r?.report],['历史索引',r?.index]]) {
      if(val) more.append(node('small',key+'  '+val))
    }
    line.append(more)
    const outcome = node('div','')
    const overall = node('div','')
    if (ev.stage==='design_verified') {
      const status=r?.status || 'pending'
      outcome.append(node('span',labels[status],'badge '+status))
      if (r?.business) outcome.append(node('small','业务会话 '+r.business))
      if (r?.reason) outcome.append(node('small',r.reason))
      if (r?.root) {
        outcome.append(node('small','根 '+r.root+' · '+r.instances+' / '+r.expected+' 实例'),
          node('small','增量 '+r.first+' → '+r.end+' · 第 '+r.attempt+' 轮'),
          node('small','几何 '+r.geometry.checked+' · 落库 '+r.storage.checked))
        overall.append(node('span',labels[r.overall],'badge '+r.overall),
          node('small','属性已核 '+r.attributes.checked),
          node('small','属性缺证 '+r.attributes.unavailable))
        if (r.attribute_gaps?.length) {
          const groups = node('details', '', 'attributeGaps')
          groups.append(node('summary','查看缺证原因'))
          for (const g of r.attribute_gaps) {
            groups.append(entry(g.field+' × '+g.count, g.reason))
          }
          overall.append(groups)
        }
      }
      for (const issue of [...(r?.errors||[]),...(r?.gaps||[])]) outcome.append(node('small',issue))
    }
    let stage = stages[ev.stage]
    if (ev.stage === 'blocked' && (state.read_only || !state.blocked)) {
      const next = state.events.slice(state.events.indexOf(ev)+1).find(e => e.stage !== 'blocked')
      stage = next && ['copy_verified','design_verified'].includes(next.stage) ? '中断后已补核' : '历史中断'
    }
    row($('events'),[new Date(ev.time).toLocaleTimeString(),stage,entry(ev.source || '—',ev.copy || '—'),line,
      outcome.childElementCount ? outcome : '—',overall.childElementCount ? overall : '—'])
  }
}
function drawDialog() {
  const d = $('dialog'), p = state.pending
  if (!p || state.busy) { if(d.open) d.close(); return }
  $('details').replaceChildren(node('div',state.project+' · '+state.mdb+' · 目标库 '+p.db))
  if (p.kind === 'copy') {
    $('confirmTitle').textContent = '确认复制 '+p.jobs.length+' 个 SITE'
    $('details').append(node('small','WORLD '+p.world))
    p.jobs.forEach(j => $('details').append(entry((j.label || '未命名 SITE')+' · '+j.source, '→ '+j.name)))
    $('warning').textContent='将向现有 Design 库保存新 SITE。请确认已完成所需备份。复制后会重新登录核对，尚不会修改副本中的元件。'
    $('confirm').textContent = '确认并复制'
  } else {
    $('confirmTitle').textContent = p.title
    $('details').append(entry(p.name,'副本 '+p.copy+' · 源 SITE '+p.source),
      entry(p.member.name, p.member.ref+' · Owner '+p.member.parent+' · '+p.member.value),
      node('small',p.match.reason))
    $('warning').textContent = '仅保存到上面的副本。操作后会重新读取 Design，并导出 RVM 复核。'
    $('confirm').textContent = '确认并执行'
  }
  const notice=node('p',routeLabel(p.db))
  if (!p.route.dbs.includes(p.db)) notice.id='routeWarning'
  $('details').append(notice)
  if (!d.open) d.showModal()
}
function options(el, options, empty) {
  const old = el.value
  el.replaceChildren(...(empty ? [opt(empty,'')] : []),...options)
  if (old && [...el.options].some(o=>o.value===old)) el.value = old
}
function render() {
  $('identity').textContent=state.project+'  /  MDB '+state.mdb+'  ·  '+state.target
  $('routing').hidden=state.read_only
  if (!state.read_only) $('context').textContent='在项目工作副本中选择源 SITE，复制到现有 Design 库。只修改新副本，源 SITE 留作对照。'
  $('routing').classList.toggle('live',state.route.mode==='live')
  $('routing').textContent=state.route.note
  $('scan').textContent=state.scanned?'重新扫描':'扫描项目'
  $('scan').disabled=state.busy || state.blocked
  $('dest').disabled=state.busy || state.blocked
  if (state.read_only) {
    $('scan').hidden=true
    document.querySelector('nav').hidden=true
    document.querySelector('h1').textContent='SITE 副本验收 · 只读'
    $('context').textContent='历史回执 '+state.session+' · 不会启动 Design 或执行写入。'
    show('audit')
  }
  alertText(state.error || (state.blocked && !state.busy ? '本轮写入已暂停。请在核对记录中检查已保存的结果。' : state.message), !!state.error || state.blocked)
  drawDialog()
  if (state.busy && initiallyLoaded) {
    for (const id of ['preview','random','suggest','refresh','recover','download']) $(id).disabled=true
    document.querySelectorAll('#items button,#sites input').forEach(e=>e.disabled=true)
    return
  }
  initiallyLoaded=true
  for (const ref of selected) if(!state.sites.some(s=>s.ref===ref && available(s))) selected.delete(ref)
  $('total').textContent=state.sites.length
  $('copiesCount').textContent=state.copies.length
  $('auditCount').textContent=state.events.length
  options($('dest'),state.targets.map(w=>opt('DB '+w.db+' · '+w.ref+(state.route.dbs.includes(w.db)?' · 实时校核':''), w.db)),'请选择可写库')
  options($('copy'),state.copies.map(c=>opt(c.site.name+' · DB '+c.site.db,c.site.ref)))
  options($('op'),Object.entries(state.actions).map(([k,v])=>opt(v,k)),'全部元件')
  drawSites()
  drawItems()
  drawAudit()
  if (!state.busy && jump) {
    if (!state.error || state.blocked) show(state.blocked ? 'audit' : jump)
    jump=''
  }
}
types.forEach((t,i)=>$('type').add(opt(t+' · '+titles[i],t)))
document.querySelectorAll('nav button').forEach(btn=>btn.onclick=()=>show(btn.dataset.page))
$('scan').onclick=()=>request({action:'scan'})
$('refresh').onclick=()=>request({action:'refresh'})
$('recover').onclick=()=>request({action:'recover'})
$('showAll').onchange=()=>state && drawAudit()
$('query').oninput=$('type').onchange=()=>state && drawSites()
$('random').onclick=recommend
$('clear').onclick=()=>{selected.clear();drawSites()}
$('dest').onchange=drawSelection
$('preview').onclick=()=>request({action:'preview_copy',selected:[...selected],db:Number($('dest').value)})
$('copy').onchange=$('op').onchange=$('member').oninput=drawItems
$('dialog').oncancel=e=>{e.preventDefault();request({action:'cancel'})}
$('cancel').onclick=()=>request({action:'cancel'})
$('confirm').onclick=()=>{
  jump=state.pending.kind==='copy'?'copies':'audit'
  request({action:'confirm',confirmation:state.pending.confirmation})
}
$('download').onclick=()=>{
  const url = URL.createObjectURL(new Blob([JSON.stringify({project:state.project,mdb:state.mdb,session:state.session,events:state.events},null,2)],{type:'application/json'}))
  const a=node('a','')
  a.href=url
  a.download='site-audit-'+state.session+'.json'
  a.click()
  setTimeout(()=>URL.revokeObjectURL(url),5000)
}
request()
