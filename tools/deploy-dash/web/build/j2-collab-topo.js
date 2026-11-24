// =========================================================================
// 异地协同拓扑（规范 047 M1）
// topoLayout / topoEdges / topoEdgeState 是纯函数，可被 web-unit.js 的 grab() 单独抽出来测。
// topoMount 按 data-node-key / data-edge-key 打补丁，刷新时不拆掉容器，留给实况动效。
// =========================================================================

function topoLayout(group, opts) {
  function normOrigin(raw) {
    const s = String(raw == null ? '' : raw).trim();
    if (!s) return '';
    try {
      const u = new URL(/^https?:\/\//i.test(s) ? s : ('http://' + s));
      return (u.protocol + '//' + u.host).toLowerCase();
    } catch (_) {
      return s.toLowerCase().replace(/\/+$/, '');
    }
  }
  function hostOf(raw) {
    const s = String(raw == null ? '' : raw).trim();
    if (!s) return '';
    try {
      const u = new URL(/^https?:\/\//i.test(s) ? s : ('http://' + s));
      return u.host || s;
    } catch (_) {
      return s;
    }
  }
  const members = Array.isArray(group && group.members) ? group.members : [];
  const buckets = [];
  const byKey = {};
  for (let i = 0; i < members.length; i++) {
    const m = members[i] || {};
    const raw = String(m.server || m.origin || '').trim();
    const key = normOrigin(raw) || 'unknown';
    if (!byKey[key]) {
      const host = hostOf(raw) || key;
      const bucket = { key: key, name: host, host: host, members: [], raws: [] };
      byKey[key] = bucket;
      buckets.push(bucket);
    }
    byKey[key].raws.push(m);
  }
  const memberCount = members.length;
  const machineCount = buckets.length;
  if (memberCount > 8 || machineCount > 4) {
    return {
      overflow: true,
      reason: '成员超过 8 个或机器超过 4 台，请改看列表视图',
      memberCount: memberCount,
      machineCount: machineCount
    };
  }
  const width = Math.max(320, Math.floor(Number(opts && opts.width) || 836));
  const pad = 8;
  const gapX = 12;
  const gapY = 12;
  const brokerW = 220;
  const brokerH = 64;
  const brokerSrc = (group && group.broker) || {};
  const broker = {
    key: 'broker',
    x: Math.round((width - brokerW) / 2),
    y: 8,
    w: brokerW,
    h: brokerH,
    host: String(brokerSrc.host || hostOf(brokerSrc.server || brokerSrc.origin || '') || ''),
    port: Number(brokerSrc.port) || 1883,
    username: String(brokerSrc.username || ''),
    server: String(brokerSrc.server || brokerSrc.origin || '')
  };
  let cols = 1;
  if (machineCount === 2) cols = 2;
  else if (machineCount > 2) {
    const across = (width - pad * 2 - gapX * (machineCount - 1)) / machineCount;
    cols = across >= 200 ? machineCount : 2;
  }
  const machineW = Math.floor((width - pad * 2 - gapX * Math.max(0, cols - 1)) / cols);
  const innerPad = 10;
  const nameH = 22;
  const nodeGap = 8;
  const nodeH = 72;
  const wantW = 168;
  const innerW = Math.max(40, machineW - innerPad * 2);
  let per = Math.floor((innerW + nodeGap) / (wantW + nodeGap));
  if (per < 1) per = 1;
  let nodeW = wantW;
  if (per * wantW + (per - 1) * nodeGap > innerW) {
    per = 1;
    nodeW = innerW;
  }
  const specs = buckets.map(bucket => {
    const n = bucket.raws.length;
    const rows = Math.max(1, Math.ceil(n / per));
    const nodesH = rows * nodeH + (rows - 1) * nodeGap;
    return { bucket: bucket, rows: rows, blockH: innerPad + nodesH + nameH };
  });
  const rowCount = Math.max(1, Math.ceil(machineCount / cols));
  const rowH = [];
  for (let r = 0; r < rowCount; r++) {
    let h = 0;
    for (let c = 0; c < cols; c++) {
      const spec = specs[r * cols + c];
      if (spec && spec.blockH > h) h = spec.blockH;
    }
    rowH.push(h);
  }
  const top0 = broker.y + broker.h + 28;
  const yOf = [];
  let cursor = top0;
  for (let r = 0; r < rowCount; r++) {
    yOf.push(cursor);
    cursor += (rowH[r] || 0) + gapY;
  }
  const machines = [];
  const nodes = [];
  for (let i = 0; i < specs.length; i++) {
    const spec = specs[i];
    const col = i % cols;
    const row = Math.floor(i / cols);
    const machine = {
      key: spec.bucket.key,
      name: spec.bucket.name,
      host: spec.bucket.host,
      x: pad + col * (machineW + gapX),
      y: yOf[row],
      w: machineW,
      h: spec.blockH,
      members: []
    };
    const list = spec.bucket.raws;
    for (let n = 0; n < list.length; n++) {
      const m = list[n];
      const loc = String(m.location || ('m' + nodes.length));
      const rowIn = Math.floor(n / per);
      const colIn = n % per;
      const inRow = Math.min(per, list.length - rowIn * per);
      const used = inRow * nodeW + (inRow - 1) * nodeGap;
      const x0 = machine.x + innerPad + Math.floor(Math.max(0, innerW - used) / 2);
      const node = {
        key: loc,
        location: loc,
        machineKey: machine.key,
        x: x0 + colIn * (nodeW + nodeGap),
        y: machine.y + innerPad + rowIn * (nodeH + nodeGap),
        w: nodeW,
        h: nodeH,
        site: String(m.site || ''),
        server: String(m.server || m.origin || ''),
        location_dbs: Array.isArray(m.location_dbs) ? m.location_dbs.slice() : [],
        broker_host: String(m.broker_host || ''),
        advertise_base: String(m.advertise_base || '')
      };
      machine.members.push(node);
      nodes.push(node);
    }
    machines.push(machine);
  }
  let bottom = broker.y + broker.h;
  for (let i = 0; i < machines.length; i++) bottom = Math.max(bottom, machines[i].y + machines[i].h);
  return {
    overflow: false,
    width: width,
    height: bottom + 72,
    broker: broker,
    machines: machines,
    nodes: nodes
  };
}

function topoEdges(group, layout) {
  function hits(x1, y1, x2, y2, nodes, a, b, pad) {
    const steps = 32;
    for (let i = 1; i < steps; i++) {
      const t = i / steps;
      const x = x1 + (x2 - x1) * t;
      const y = y1 + (y2 - y1) * t;
      for (let k = 0; k < nodes.length; k++) {
        const n = nodes[k];
        if (!n || n === a || n === b || n.location === a.location || n.location === b.location) continue;
        if (x > n.x - pad && x < n.x + n.w + pad && y > n.y - pad && y < n.y + n.h + pad) return true;
      }
    }
    return false;
  }
  function sideLine(a, b, sign) {
    const off = sign * 7;
    const acx = a.x + a.w / 2;
    const acy = a.y + a.h / 2;
    const bcx = b.x + b.w / 2;
    const bcy = b.y + b.h / 2;
    if (Math.abs(acx - bcx) + 1 < Math.abs(acy - bcy)) {
      const y1 = acy <= bcy ? a.y + a.h : a.y;
      const y2 = acy <= bcy ? b.y : b.y + b.h;
      return [[acx + off, y1], [bcx + off, y2]];
    }
    const leftToRight = acx <= bcx;
    const x1 = leftToRight ? a.x + a.w : a.x;
    const x2 = leftToRight ? b.x : b.x + b.w;
    return [[x1, acy + off], [x2, bcy + off]];
  }
  function clearX(node, y1, y2, nodes) {
    const candidates = [node.x + node.w / 2, node.x - 6, node.x + node.w + 6];
    for (let i = 0; i < candidates.length; i++) {
      const x = candidates[i];
      if (!hits(x, y1, x, y2, nodes, node, node, 0)) return x;
    }
    return node.x + node.w / 2;
  }
  if (!layout || layout.overflow) return [];
  const members = Array.isArray(group && group.members) ? group.members : [];
  const nodes = layout.nodes || [];
  const byLoc = {};
  for (let i = 0; i < nodes.length; i++) byLoc[nodes[i].location] = nodes[i];
  const port = Number(group && group.broker && group.broker.port) || 1883;
  const broker = layout.broker;
  const edges = [];
  for (let i = 0; i < members.length; i++) {
    const m = members[i] || {};
    const loc = String(m.location || ('m' + i));
    const node = byLoc[loc];
    if (!node || !broker) continue;
    edges.push({
      key: 'mqtt:' + loc,
      kind: 'mqtt',
      from: loc,
      to: 'broker',
      label: String(m.broker_host || '') + ':' + port,
      points: [[broker.x + broker.w / 2, broker.y + broker.h], [node.x + node.w / 2, node.y]]
    });
  }
  for (let i = 0; i < members.length; i++) {
    const a = members[i] || {};
    const dbs = Array.isArray(a.location_dbs) ? a.location_dbs : [];
    if (!dbs.length) continue;
    const locA = String(a.location || ('m' + i));
    const na = byLoc[locA];
    if (!na) continue;
    for (let j = 0; j < members.length; j++) {
      if (i === j) continue;
      const b = members[j] || {};
      const locB = String(b.location || ('m' + j));
      if (locA === locB) continue;
      const nb = byLoc[locB];
      if (!nb) continue;
      const sign = locA < locB ? 1 : -1;
      const acx = na.x + na.w / 2;
      const acy = na.y + na.h / 2;
      const bcx = nb.x + nb.w / 2;
      const bcy = nb.y + nb.h / 2;
      let points;
      if (!hits(acx, acy, bcx, bcy, nodes, na, nb, 6)) {
        points = sideLine(na, nb, sign);
      } else {
        let lane = Math.max(na.y + na.h, nb.y + nb.h) + (sign > 0 ? 12 : 26);
        for (let guard = 0; guard < 6; guard++) {
          if (!hits(acx, lane, bcx, lane, nodes, na, nb, 1)) break;
          lane += 16;
        }
        const x1 = clearX(na, na.y + na.h, lane, nodes);
        const x2 = clearX(nb, nb.y + nb.h, lane, nodes);
        points = [[x1, na.y + na.h], [x1, lane], [x2, lane], [x2, nb.y + nb.h]];
      }
      edges.push({
        key: 'dl:' + locA + '->' + locB,
        kind: 'download',
        from: locA,
        to: locB,
        dbs: dbs.slice(),
        points: points
      });
    }
  }
  return edges;
}

function topoEdgeState(edges, snapRows) {
  function rowMap(rows) {
    const map = {};
    const list = Array.isArray(rows) ? rows : [];
    for (let i = 0; i < list.length; i++) {
      const row = list[i];
      if (row && row.location) map[row.location] = row;
    }
    return map;
  }
  function inboxItems(row) {
    const box = row && row.inbox;
    if (!box) return [];
    if (Array.isArray(box)) return box;
    return Array.isArray(box.items) ? box.items : [];
  }
  function peerItems(row) {
    const box = row && row.peers;
    if (!box) return [];
    if (Array.isArray(box)) return box;
    return Array.isArray(box.items) ? box.items : [];
  }
  const byLoc = rowMap(snapRows);
  const list = Array.isArray(edges) ? edges : [];
  const out = [];
  for (let i = 0; i < list.length; i++) {
    const edge = list[i] || {};
    const fromRow = byLoc[edge.from];
    const toRow = byLoc[edge.to];
    let state = 'idle';
    let deadCount = 0;
    let lagCount = 0;
    let reason = '';
    const deadItems = [];
    if (edge.kind === 'mqtt') {
      const st = fromRow && fromRow.status;
      if (!st) state = 'idle';
      else {
        const pub = st.publisher && st.publisher.state;
        const sub = st.subscriber && st.subscriber.state;
        if (pub === 'connected' && sub === 'connected') state = 'ok';
        else if (pub === 'disconnected' || sub === 'disconnected') {
          state = 'bad';
          reason = (st.publisher && st.publisher.last_error) || (st.subscriber && st.subscriber.last_error) || '连接断开';
        } else state = 'warn';
      }
    } else {
      const items = inboxItems(toRow);
      for (let k = 0; k < items.length; k++) {
        const it = items[k];
        if (!it || it.state !== 'dead') continue;
        const src = it.location || it.from || '';
        if (src !== edge.from) continue;
        deadCount += 1;
        deadItems.push({
          id: it.id || '',
          dbnum: it.dbnum,
          file_name: it.file_name || '',
          last_error: it.last_error || '',
          declared_sesno: it.declared_sesno,
          location: src,
          state: it.state
        });
      }
      const peers = peerItems(fromRow);
      const lagDbs = [];
      for (let p = 0; p < peers.length; p++) {
        const peer = peers[p];
        if (!peer || peer.location !== edge.to) continue;
        const lags = Array.isArray(peer.lag) ? peer.lag : [];
        let saw = false;
        for (let j = 0; j < lags.length; j++) {
          const lag = lags[j];
          if (!lag || (lag.status !== 'behind' && lag.status !== 'never_received')) continue;
          saw = true;
          lagCount += 1;
          if (lag.dbnum != null) lagDbs.push(lag.dbnum);
        }
        if (!saw && Number(peer.behind_count) > 0) lagCount += Number(peer.behind_count);
      }
      if (deadCount) {
        state = 'bad';
        const bits = [];
        for (let d = 0; d < deadItems.length; d++) {
          const item = deadItems[d];
          const db = item.dbnum != null ? ('库 ' + item.dbnum + '：') : '';
          bits.push(db + (item.last_error || '死信'));
        }
        reason = bits.join('；');
      } else if (lagCount) {
        state = 'warn';
        reason = lagDbs.length ? ('滞后 ' + lagDbs.join('、')) : ('滞后 ' + lagCount + ' 个库');
      } else if (fromRow || toRow) state = 'ok';
      else state = 'idle';
    }
    const next = {
      key: edge.key,
      kind: edge.kind,
      from: edge.from,
      to: edge.to,
      label: edge.label,
      points: edge.points,
      state: state,
      deadCount: deadCount,
      lagCount: lagCount,
      reason: reason,
      deadItems: deadItems
    };
    if (edge.dbs) next.dbs = edge.dbs;
    out.push(next);
  }
  return out;
}

function topoByKey(root, attr, key) {
  if (!root) return null;
  const kids = root.children || [];
  for (let i = 0; i < kids.length; i++) {
    if (kids[i].getAttribute(attr) === key) return kids[i];
  }
  return null;
}

function topoDropMissing(root, attr, keep) {
  if (!root) return;
  const gone = [];
  const kids = root.children || [];
  for (let i = 0; i < kids.length; i++) {
    if (!keep[kids[i].getAttribute(attr)]) gone.push(kids[i]);
  }
  for (let i = 0; i < gone.length; i++) gone[i].remove();
}

function topoPlace(el, box) {
  el.style.left = box.x + 'px';
  el.style.top = box.y + 'px';
  el.style.width = box.w + 'px';
  el.style.height = box.h + 'px';
}

function topoSlot(el, name, text) {
  const node = el.querySelector('[data-slot="' + name + '"]');
  const value = text == null ? '' : String(text);
  if (node && node.textContent !== value) node.textContent = value;
}

function topoPathD(points) {
  if (!points || !points.length) return '';
  let d = 'M' + points[0][0] + ' ' + points[0][1];
  for (let i = 1; i < points.length; i++) d += ' L' + points[i][0] + ' ' + points[i][1];
  return d;
}

function topoArrowPoints(points) {
  if (!points || points.length < 2) return '';
  const b = points[points.length - 1];
  const a = points[points.length - 2];
  const dx = b[0] - a[0];
  const dy = b[1] - a[1];
  const len = Math.sqrt(dx * dx + dy * dy) || 1;
  const ux = dx / len;
  const uy = dy / len;
  const p1x = b[0] - ux * 8 - uy * 4;
  const p1y = b[1] - uy * 8 + ux * 4;
  const p2x = b[0] - ux * 8 + uy * 4;
  const p2y = b[1] - uy * 8 - ux * 4;
  return b[0] + ',' + b[1] + ' ' + p1x + ',' + p1y + ' ' + p2x + ',' + p2y;
}

function topoEnsureCard(parent, key, kind) {
  let el = topoByKey(parent, 'data-node-key', key);
  if (el) return el;
  el = document.createElement('div');
  el.setAttribute('data-node-key', key);
  el.setAttribute('data-collab-act', 'topo-node');
  if (kind === 'broker') {
    el.className = 'ct-broker';
    el.innerHTML = '<div class="ct-k">broker</div><div class="ct-sub" data-slot="a"></div><div class="ct-sub" data-slot="b"></div>';
  } else if (kind === 'machine') {
    el.className = 'ct-machine';
    el.removeAttribute('data-collab-act');
    el.innerHTML = '<div class="ct-machine-name" data-slot="name"></div>';
  } else {
    el.className = 'ct-node';
    el.innerHTML = '<div class="ct-k" data-slot="name"></div><div class="ct-loc" data-slot="loc"></div><div class="ct-dbs" data-slot="dbs"></div><div class="ct-meta" data-slot="meta"></div><div class="ct-live-line" data-slot="live"></div><div class="ct-node-prog hidden" data-slot="prog"><div class="ct-node-prog-fill" data-slot="prog-fill"></div></div>';
  }
  parent.appendChild(el);
  return el;
}

function topoEnsureEdge(svg, key) {
  let g = topoByKey(svg, 'data-edge-key', key);
  if (g) return g;
  const ns = 'http://www.w3.org/2000/svg';
  g = document.createElementNS(ns, 'g');
  g.setAttribute('data-edge-key', key);
  g.setAttribute('data-collab-act', 'topo-edge');
  const hit = document.createElementNS(ns, 'path');
  hit.setAttribute('class', 'ct-hit');
  const line = document.createElementNS(ns, 'path');
  line.setAttribute('class', 'ct-line');
  const arrow = document.createElementNS(ns, 'polygon');
  arrow.setAttribute('class', 'ct-arrow');
  const dot = document.createElementNS(ns, 'circle');
  dot.setAttribute('class', 'ct-fly-dot hidden');
  dot.setAttribute('r', '4');
  const text = document.createElementNS(ns, 'text');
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

function topoMount(host, model) {
  if (!host || !model || !model.layout || model.layout.overflow) return;
  const layout = model.layout;
  const edges = model.edges || [];
  const selected = model.selected || '';
  let machines = host.querySelector('[data-collab-topo-machines]');
  let svg = host.querySelector('[data-collab-topo-svg]');
  let cards = host.querySelector('[data-collab-topo-nodes]');
  if (!machines || !svg || !cards) {
    host.textContent = '';
    machines = document.createElement('div');
    machines.setAttribute('data-collab-topo-machines', '');
    machines.className = 'ct-layer';
    svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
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
  const keepM = {};
  const list = layout.machines || [];
  for (let i = 0; i < list.length; i++) {
    const m = list[i];
    keepM[m.key] = true;
    const el = topoEnsureCard(machines, m.key, 'machine');
    topoPlace(el, m);
    topoSlot(el, 'name', m.name || m.host || '');
  }
  topoDropMissing(machines, 'data-node-key', keepM);
  const keepN = { broker: true };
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
    const liveSlot = el.querySelector('[data-slot="live"]');
    if (liveSlot) {
      const liveText = face.liveText || '';
      const taskId = face.taskId || '';
      if (taskId) {
        const html = esc(liveText) + ' <button type="button" class="btn-link ct-task-jump" data-collab-act="go-task" data-task-id="' + esc(taskId) + '">查看 →</button>';
        if (liveSlot._h !== html) { liveSlot._h = html; liveSlot.innerHTML = html; }
      } else {
        liveSlot._h = '';
        if (liveSlot.textContent !== liveText) liveSlot.textContent = liveText;
      }
      liveSlot.setAttribute('data-live-state', face.liveState || 'idle');
    }
    const progBox = el.querySelector('[data-slot="prog"]');
    const progFill = el.querySelector('[data-slot="prog-fill"]');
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
  const keepE = {};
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
            anim = document.createElementNS('http://www.w3.org/2000/svg', 'animateMotion');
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
