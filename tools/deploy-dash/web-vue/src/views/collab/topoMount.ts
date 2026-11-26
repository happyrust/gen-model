// 协同拓扑图的挂载：接替旧分片 j2-collab-topo.js 的 topoEnsureCard、topoEnsureEdge、topoMount，逐句对照。
// 卡片和连线按 key 就地更新（没有就建、多了就删），轮询时元素不重建，飞点和流动的动画也就不会重头开始。
// 宿主元素里的东西全由这里管，组件模板里宿主元素要是空的。
// 旧实现用 innerHTML 写卡片里的固定结构和「查看 →」按钮，这里改用 DOM 接口拼，拼出来的元素一样。
import { topoArrowPoints, topoByKey, topoDropMissing, topoPathD, topoPlace, topoSlot } from '../../domain/collabTopo.js';
import type { CollabData } from '../../stores/collabStore';

type Loose = CollabData;
const SVG_NS = 'http://www.w3.org/2000/svg';

// 建一个带 class 和属性的 div，文字可选
function div(cls: string, attrs: Record<string, string>, text?: string): HTMLDivElement {
  const el = document.createElement('div');
  el.className = cls;
  for (const k of Object.keys(attrs)) el.setAttribute(k, attrs[k]);
  if (text != null) el.textContent = text;
  return el;
}

// 旧的 topoEnsureCard(parent, key, kind)：kind 是 broker、machine 或成员卡片
function topoEnsureCard(parent: Element, key: string, kind: string): HTMLElement {
  let el = topoByKey(parent, 'data-node-key', key) as HTMLElement | null;
  if (el) return el;
  el = document.createElement('div');
  el.setAttribute('data-node-key', key);
  el.setAttribute('data-collab-act', 'topo-node');
  if (kind === 'broker') {
    el.className = 'ct-broker';
    el.append(div('ct-k', {}, 'broker'), div('ct-sub', { 'data-slot': 'a' }), div('ct-sub', { 'data-slot': 'b' }));
  } else if (kind === 'machine') {
    el.className = 'ct-machine';
    el.removeAttribute('data-collab-act');
    el.append(div('ct-machine-name', { 'data-slot': 'name' }));
  } else {
    el.className = 'ct-node';
    const prog = div('ct-node-prog hidden', { 'data-slot': 'prog' });
    prog.append(div('ct-node-prog-fill', { 'data-slot': 'prog-fill' }));
    el.append(
      div('ct-k', { 'data-slot': 'name' }), div('ct-loc', { 'data-slot': 'loc' }), div('ct-dbs', { 'data-slot': 'dbs' }),
      div('ct-meta', { 'data-slot': 'meta' }), div('ct-live-line', { 'data-slot': 'live' }), prog
    );
  }
  parent.appendChild(el);
  return el;
}

// 旧的 topoEnsureEdge(svg, key)：一条连线是点击区、线、箭头、飞点和标签五件
function topoEnsureEdge(svg: Element, key: string): Element {
  let g = topoByKey(svg, 'data-edge-key', key) as Element | null;
  if (g) return g;
  g = document.createElementNS(SVG_NS, 'g');
  g.setAttribute('data-edge-key', key);
  g.setAttribute('data-collab-act', 'topo-edge');
  const hit = document.createElementNS(SVG_NS, 'path');
  hit.setAttribute('class', 'ct-hit');
  const line = document.createElementNS(SVG_NS, 'path');
  line.setAttribute('class', 'ct-line');
  const arrow = document.createElementNS(SVG_NS, 'polygon');
  arrow.setAttribute('class', 'ct-arrow');
  const dot = document.createElementNS(SVG_NS, 'circle');
  dot.setAttribute('class', 'ct-fly-dot hidden');
  dot.setAttribute('r', '4');
  const text = document.createElementNS(SVG_NS, 'text');
  text.setAttribute('class', 'ct-elabel');
  text.setAttribute('text-anchor', 'middle');
  g.appendChild(hit);
  g.appendChild(line);
  g.appendChild(arrow);
  g.appendChild(dot);
  g.appendChild(text);
  svg.appendChild(g);
  return g;
}

// 成员卡片底部的实况行：有增量任务时后面跟一个「查看 →」（旧实现拼成 文字 + 空格 + 按钮 写进 innerHTML），内容没变就不重建
function paintLive(slot: HTMLElement & { _h?: string }, liveText: string, taskId: string): void {
  if (taskId) {
    const sig = liveText + '\n' + taskId;
    if (slot._h === sig) return;
    slot._h = sig;
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'btn-link ct-task-jump';
    btn.setAttribute('data-collab-act', 'go-task');
    btn.setAttribute('data-task-id', taskId);
    btn.textContent = '查看 →';
    slot.textContent = '';
    slot.append(document.createTextNode(liveText + ' '), btn);
  } else {
    slot._h = '';
    if (slot.textContent !== liveText) slot.textContent = liveText;
  }
}

/**
 * 旧的 topoMount(host, model)：model 是 { layout, edges, selected, faces, broker, reducedMotion }。
 * layout、edges 来自 domain/collabTopo.js 的 topoLayout、topoEdges；布局超限（overflow）时什么都不画，由调用处写原因。
 */
export function topoMount(host: HTMLElement, model: Loose): void {
  if (!host || !model || !model.layout || model.layout.overflow) return;
  const layout = model.layout;
  const edges = model.edges || [];
  const selected = model.selected || '';
  let machines = host.querySelector('[data-collab-topo-machines]') as HTMLElement | null;
  let svg = host.querySelector('[data-collab-topo-svg]') as SVGSVGElement | null;
  let cards = host.querySelector('[data-collab-topo-nodes]') as HTMLElement | null;
  if (!machines || !svg || !cards) {
    host.textContent = '';
    machines = document.createElement('div');
    machines.setAttribute('data-collab-topo-machines', '');
    machines.className = 'ct-layer';
    svg = document.createElementNS(SVG_NS, 'svg');
    svg.setAttribute('data-collab-topo-svg', '');
    svg.setAttribute('class', 'ct-svg');
    cards = document.createElement('div');
    cards.setAttribute('data-collab-topo-nodes', '');
    cards.className = 'ct-layer ct-cards';
    host.appendChild(machines);
    host.appendChild(svg);
    host.appendChild(cards);
  }
  host.style.height = layout.height + 'px';
  host.classList.toggle('ct-reduced-motion', !!model.reducedMotion);
  svg.setAttribute('viewBox', '0 0 ' + layout.width + ' ' + layout.height);
  svg.setAttribute('width', String(layout.width));
  svg.setAttribute('height', String(layout.height));
  // 机器框
  const keepM: Record<string, boolean> = {};
  const list = layout.machines || [];
  for (let i = 0; i < list.length; i++) {
    const m = list[i];
    keepM[m.key] = true;
    const el = topoEnsureCard(machines, m.key, 'machine');
    topoPlace(el, m);
    topoSlot(el, 'name', m.name || m.host || '');
  }
  topoDropMissing(machines, 'data-node-key', keepM);
  // 中继和成员卡片
  const keepN: Record<string, boolean> = { broker: true };
  const brokerEl = topoEnsureCard(cards, 'broker', 'broker');
  topoPlace(brokerEl, layout.broker);
  const brokerFace = model.broker || {};
  topoSlot(brokerEl, 'a', brokerFace.a || '');
  topoSlot(brokerEl, 'b', brokerFace.b || '');
  brokerEl.setAttribute('data-state', brokerFace.state || '');
  brokerEl.classList.toggle('ct-broker-on', selected === 'node:broker');
  const faces = model.faces || {};
  const nodes = layout.nodes || [];
  for (let i = 0; i < nodes.length; i++) {
    const node = nodes[i];
    keepN[node.key] = true;
    const el = topoEnsureCard(cards, node.key, 'node');
    topoPlace(el, node);
    const face = faces[node.key] || {};
    topoSlot(el, 'name', face.name || node.site || node.location);
    topoSlot(el, 'loc', face.loc || node.location);
    topoSlot(el, 'dbs', face.dbs || '');
    topoSlot(el, 'meta', face.meta || '');
    const liveSlot = el.querySelector('[data-slot="live"]') as HTMLElement | null;
    if (liveSlot) {
      paintLive(liveSlot, face.liveText || '', face.taskId || '');
      liveSlot.setAttribute('data-live-state', face.liveState || 'idle');
    }
    const progBox = el.querySelector('[data-slot="prog"]') as HTMLElement | null;
    const progFill = el.querySelector('[data-slot="prog-fill"]') as HTMLElement | null;
    if (progBox && progFill) {
      const showProg = face.percent != null && (face.liveState === 'downloading' || face.liveState === 'landing');
      progBox.classList.toggle('hidden', !showProg);
      if (showProg) progFill.style.width = Math.max(0, Math.min(100, Number(face.percent) || 0)) + '%';
    }
    el.setAttribute('data-state', face.state || '');
    el.classList.toggle('ct-node-flash', !!(face.flash && !model.reducedMotion));
    el.classList.toggle('ct-node-on', selected === 'node:' + node.key);
  }
  topoDropMissing(cards, 'data-node-key', keepN);
  // 连线
  const keepE: Record<string, boolean> = {};
  for (let i = 0; i < edges.length; i++) {
    const edge = edges[i];
    if (!edge || !edge.key) continue;
    keepE[edge.key] = true;
    const g = topoEnsureEdge(svg, edge.key);
    const kind = edge.kind === 'download' ? 'ct-edge-download' : 'ct-edge-mqtt';
    const st = edge.state || 'idle';
    const liveSt = edge.liveState ? (' ct-live-' + edge.liveState) : '';
    const flowCls = edge.flowing && !model.reducedMotion ? ' ct-edge-flow' : '';
    const on = selected === 'edge:' + edge.key;
    g.setAttribute('class', 'ct-edge ' + kind + ' ct-edge-' + st + liveSt + flowCls + (on ? ' ct-edge-on' : ''));
    const d = topoPathD(edge.points);
    const paths = g.querySelectorAll('path');
    if (paths[0]) paths[0].setAttribute('d', d);
    if (paths[1]) paths[1].setAttribute('d', d);
    const poly = g.querySelector('polygon');
    if (poly) poly.setAttribute('points', topoArrowPoints(edge.points));
    const dot = g.querySelector('circle');
    if (dot) {
      const pts = edge.points || [];
      const showDot = !!(edge.flying && !model.reducedMotion && pts.length >= 2);
      dot.classList.toggle('hidden', !showDot);
      if (showDot) {
        // 4 点绕障折线取水平中间段中点，避免飞点偏离折线落到其它节点卡片上
        let mx;
        let my;
        if (pts.length >= 4) {
          mx = (pts[1][0] + pts[2][0]) / 2;
          my = (pts[1][1] + pts[2][1]) / 2;
        } else {
          const p0 = pts[0];
          const p1 = pts[pts.length - 1];
          mx = (p0[0] + p1[0]) / 2;
          my = (p0[1] + p1[1]) / 2;
        }
        dot.setAttribute('cx', String(mx));
        dot.setAttribute('cy', String(my));
        let anim = dot.querySelector('animateMotion');
        if (typeof document.createElementNS === 'function') {
          if (!anim) {
            anim = document.createElementNS(SVG_NS, 'animateMotion');
            anim.setAttribute('dur', '0.9s');
            anim.setAttribute('repeatCount', 'indefinite');
            dot.appendChild(anim);
          }
          if (anim.setAttribute) {
            dot.setAttribute('cx', '0');
            dot.setAttribute('cy', '0');
            anim.setAttribute('path', d);
          }
        }
      }
    }
    const text = g.querySelector('text');
    if (text && edge.points && edge.points.length) {
      const pts = edge.points;
      let lx;
      let ly;
      if (pts.length >= 4) {
        lx = (pts[1][0] + pts[2][0]) / 2;
        ly = pts[1][1] - 4;
      } else {
        lx = (pts[0][0] + pts[pts.length - 1][0]) / 2;
        ly = (pts[0][1] + pts[pts.length - 1][1]) / 2 - 6;
      }
      text.setAttribute('x', String(lx));
      text.setAttribute('y', String(ly));
      let label = edge.liveChip || edge.label || '';
      if (!label && edge.dbs && edge.dbs.length) label = edge.dbs.join(' ');
      if (!edge.liveChip && edge.deadCount) label = (label ? label + ' ' : '') + '死信 ' + edge.deadCount;
      else if (!edge.liveChip && edge.lagCount) label = (label ? label + ' ' : '') + '滞后 ' + edge.lagCount;
      if (text.textContent !== label) text.textContent = label;
    }
  }
  topoDropMissing(svg, 'data-edge-key', keepE);
}
