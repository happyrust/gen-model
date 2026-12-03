<script setup lang="ts">
// 数据库原始二进制 Hex 诊断弹窗：面向内网不可导出场景，提供报错页自动定位、物理页/偏移跳转、高对比拍照大字模式与整段诊断复制。
import { computed } from 'vue';
import ModalFrame from '../components/common/ModalFrame.vue';
import AppIcon from '../components/icons/AppIcon.vue';
import { useHexStore } from '../stores/hexStore';
import { useUiStore } from '../stores/uiStore';

const hex = useHexStore();
const ui = useUiStore();

const LENGTHS = [256, 512, 1024, 2048];

const rangeLabel = computed(() => {
  const d = hex.dump;
  if (!d) return '—';
  const end = d.offset + d.actual_length;
  return `0x${d.offset.toString(16).padStart(8, '0')}..0x${end.toString(16).padStart(8, '0')} (${d.actual_length} B)`;
});

const pageLabel = computed(() => {
  const d = hex.dump;
  if (!d) return '—';
  return d.page != null ? `Extent ${d.extent} · Page ${d.page} / ${d.page_count}` : `Extent ${d.extent}`;
});

const hexLinesText = computed(() => {
  const d = hex.dump;
  if (!d || !d.lines.length) return '（该范围内无字节数据）';
  return d.lines.map((l) => `${l.offset_hex}  ${l.hex}  |${l.ascii}|`).join('\n');
});

const displayReason = computed(() => hex.errorReason || hex.dump?.error_reason || '');
</script>

<template>
  <ModalFrame id="binary-hex-modal" labelledby="binary-hex-title" size="modal-hex" @close="hex.closeHex()">
    <div class="modal-head">
      <div class="hex-head-title">
        <h2 id="binary-hex-title">二进制 Hex 排查</h2>
        <span class="st-pill warn">库 {{ hex.dbnum }}</span>
        <span v-if="hex.dump?.auto_located_from" class="hex-loc-badge">已自动定位：{{ hex.dump.auto_located_from }}</span>
      </div>
      <div class="modal-head-tools">
        <button
          type="button"
          class="btn-sm"
          :class="{ primary: hex.photoMode }"
          data-act="hex-photo-mode"
          :aria-pressed="hex.photoMode ? 'true' : 'false'"
          @click="hex.togglePhotoMode()"
        >
          {{ hex.photoMode ? '退出拍照模式' : '拍照模式 (高对比大字)' }}
        </button>
        <button
          id="hex-copy-btn"
          type="button"
          class="btn-sm primary"
          data-act="hex-copy-report"
          :disabled="!hex.dump"
          @click="hex.copyReport()"
        >
          复制完整诊断
        </button>
        <button class="icon-btn" aria-label="关闭" @click="hex.closeHex()"><AppIcon name="x" /></button>
      </div>
    </div>

    <div class="modal-body hex-body">
      <div class="hex-toolbar">
        <div class="hex-toolbar-group">
          <button type="button" class="btn-sm" data-act="hex-jump-auto" @click="hex.jumpAuto()">定位报错位置</button>
          <button type="button" class="btn-sm" data-act="hex-jump-header" @click="hex.jumpHeader()">文件头 (Page 0)</button>
          <button type="button" class="btn-sm" data-act="hex-prev" :disabled="!hex.dump || hex.dump.offset === 0" @click="hex.jumpPrev()">上一段</button>
          <button type="button" class="btn-sm" data-act="hex-next" :disabled="!hex.dump || !hex.dump.truncated" @click="hex.jumpNext()">下一段</button>
        </div>

        <div class="hex-toolbar-group">
          <label class="hex-lbl">Ext <input v-model="hex.extentInput" type="number" min="1" max="65535" class="hex-inp sm" /></label>
          <label class="hex-lbl">Page <input v-model="hex.pageInput" type="number" min="0" class="hex-inp md" /></label>
          <button type="button" class="btn-sm" data-act="hex-go-page" @click="hex.jumpPage()">按页跳</button>
          <label class="hex-lbl">Offset <input v-model="hex.offsetInput" type="text" placeholder="0x17800" class="hex-inp lg" /></label>
          <button type="button" class="btn-sm" data-act="hex-go-offset" @click="hex.jumpOffset()">按偏移跳</button>
          <label class="hex-lbl">
            长度
            <select class="hex-inp md" :value="hex.length" @change="hex.setLength(Number(($event.target as HTMLSelectElement).value))">
              <option v-for="n in LENGTHS" :key="n" :value="n">{{ n }} B</option>
            </select>
          </label>
        </div>
      </div>

      <div v-if="hex.needLogin" class="hex-notice warn">
        <span>读取数据库原始二进制需要登录验证。</span>
        <button type="button" class="btn-sm primary" data-act="hex-login" @click="ui.openTokenModal()">登录</button>
      </div>
      <div v-else-if="hex.err" class="hex-notice bad">{{ hex.err }}</div>
      <div v-else-if="hex.loading && !hex.dump" class="hex-notice">正在读取二进制页内容…</div>

      <div v-if="hex.dump" id="hex-capture-card" class="hex-card" :class="{ 'is-photo': hex.photoMode }">
        <div v-if="displayReason" class="hex-err-banner">
          <strong>错误信息：</strong>{{ displayReason }}
        </div>

        <div class="hex-meta-grid">
          <div class="hex-kv"><span class="k">文件</span><span class="v">{{ hex.dump.file_name }} ({{ hex.dump.file_size }} B)</span></div>
          <div class="hex-kv"><span class="k">物理页</span><span class="v">{{ pageLabel }}</span></div>
          <div class="hex-kv"><span class="k">页大小</span><span class="v">{{ hex.dump.page_size_bytes }} B ({{ hex.dump.page_size_words ?? '坏' }} words)<span v-if="hex.dump.page_size_assumed" class="hex-assumed"> 按2048推算</span></span></div>
          <div class="hex-kv"><span class="k">偏移范围</span><span class="v">{{ rangeLabel }}</span></div>
          <div class="hex-kv"><span class="k">页类型(BE)</span><span class="v">{{ hex.dump.page_type_hex ? `${hex.dump.page_type_hex} (${hex.dump.page_type_be})` : '非页首对齐' }}</span></div>
          <div class="hex-kv"><span class="k">前 4 字(BE)</span><span class="v">{{ hex.dump.first_words_be.join(' ') || '—' }}</span></div>
          <div class="hex-kv hex-kv-wide"><span class="k">分片 SHA256</span><span class="v">{{ hex.dump.slice_sha256 }}</span></div>
        </div>

        <pre class="hex-pre">{{ hexLinesText }}</pre>
      </div>
    </div>

    <div class="modal-foot">
      <span class="grow hex-foot-tip">内网无法导出文件时，可切「拍照模式」拍下此框完整十六进制数据，或点右上角「复制完整诊断」。</span>
      <button type="button" class="btn-sm" @click="hex.closeHex()">关闭</button>
    </div>
  </ModalFrame>
</template>

<style scoped>
.hex-head-title { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }
.hex-loc-badge { font-size: 12px; color: var(--accent-text); background: var(--accent-bg); padding: 2px 8px; border-radius: 999px; border: 1px solid var(--accent-line); }
.hex-body { gap: 10px; }
.hex-toolbar { display: flex; flex-direction: column; gap: 8px; padding: 10px 12px; border: 1px solid var(--line); border-radius: var(--radius); background: var(--soft); }
.hex-toolbar-group { display: flex; align-items: center; gap: 6px; flex-wrap: wrap; }
.hex-lbl { display: inline-flex; align-items: center; gap: 4px; font-size: 12px; color: var(--muted); }
.hex-inp { height: 26px; padding: 2px 6px; border: 1px solid var(--line); border-radius: var(--radius); background: var(--page); color: var(--ink); font-family: var(--mono); font-size: 12px; }
.hex-inp.sm { width: 54px; }
.hex-inp.md { width: 76px; }
.hex-inp.lg { width: 108px; }
.hex-notice { display: flex; align-items: center; justify-content: space-between; gap: 8px; padding: 10px 12px; border-radius: var(--radius); border: 1px solid var(--line); background: var(--soft); font-size: 13px; }
.hex-notice.warn { border-color: var(--warn-line); background: var(--warn-bg); color: var(--warn-ink); }
.hex-notice.bad { border-color: var(--bad-line); background: var(--bad-bg); color: var(--bad-ink); }
.hex-card { display: flex; flex-direction: column; gap: 10px; padding: 12px; border: 1px solid var(--line); border-radius: var(--radius-lg); background: var(--page); }
.hex-err-banner { padding: 8px 10px; border-radius: var(--radius); background: var(--warn-bg); border: 1px solid var(--warn-line); color: var(--warn-ink); font-size: 12px; word-break: break-word; user-select: text; }
.hex-meta-grid { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 6px 14px; font-size: 12px; }
.hex-kv { display: grid; grid-template-columns: 78px minmax(0, 1fr); gap: 6px; min-width: 0; }
.hex-kv-wide { grid-column: 1 / -1; }
.hex-kv .k { color: var(--muted); }
.hex-kv .v { font-family: var(--mono); word-break: break-all; user-select: text; }
.hex-assumed { color: var(--warn-text); font-weight: 600; }
.hex-pre { margin: 0; padding: 10px 12px; border: 1px solid var(--line); border-radius: var(--radius); background: var(--soft); font-family: var(--mono); font-size: 12.5px; line-height: 1.48; overflow-x: auto; white-space: pre; user-select: text; color: var(--ink); }
.hex-card.is-photo { background: #ffffff; color: #000000; border: 2px solid #000000; padding: 14px 16px; }
.hex-card.is-photo .hex-err-banner { background: #fff8e1; color: #000000; border: 1.5px solid #000000; font-size: 13px; }
.hex-card.is-photo .hex-kv .k { color: #222222; font-weight: 600; }
.hex-card.is-photo .hex-kv .v { color: #000000; font-size: 13px; font-weight: 600; }
.hex-card.is-photo .hex-pre { background: #ffffff; color: #000000; border: 1.5px solid #000000; font-size: 14.5px; font-weight: 600; line-height: 1.55; }
.hex-foot-tip { font-size: 12px; color: var(--muted); }
</style>
