<script setup lang="ts">
// 数据库原始二进制 Hex 诊断弹窗：面向内网不可导出场景，提供报错页自动定位、物理页/偏移跳转、高对比拍照大字模式与整段诊断复制。
import { computed } from 'vue';
import ModalFrame from '../components/common/ModalFrame.vue';
import AppIcon from '../components/icons/AppIcon.vue';
import { dumpSource, sourceText, useHexStore, type HexHighlight } from '../stores/hexStore';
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

function lineMarked(offset: number, highlights: HexHighlight[] | undefined): boolean {
  if (!highlights?.length) return false;
  const lineEnd = offset + 16;
  return highlights.some((h) => h.offset < lineEnd && offset < h.offset + h.len);
}

const hexLinesText = computed(() => {
  const d = hex.dump;
  if (!d || !d.lines.length) return '（该范围内无字节数据）';
  return d.lines
    .map((l) => {
      if (l.crc8) {
        const mark = lineMarked(l.offset, d.highlights) ? ' !' : '';
        return `${l.offset_hex}  ${l.hex}  |${l.ascii.padEnd(16, ' ')}|  ${l.crc8}${mark}`;
      }
      return `${l.offset_hex}  ${l.hex}  |${l.ascii}|`;
    })
    .join('\n');
});

function markLabel(h: HexHighlight): string {
  return `0x${h.offset.toString(16).padStart(8, '0')}+${h.len}`;
}

const pageTypeLabel = computed(() => {
  const d = hex.dump;
  if (!d || !d.page_type_hex) return '非页首对齐';
  const kind = d.page_kind ? ` · ${d.page_kind}` : '';
  return `${d.page_type_hex} (${d.page_type_be})${kind}`;
});

const displayReason = computed(() => hex.errorReason || hex.dump?.error_reason || '');
const srcText = computed(() => (hex.dump ? sourceText(hex.dump) : ''));
// 要的是失败时保存的字节，拿到的却是当前文件（老后端，或那条记录没存字节）。
const srcFallback = computed(() => !!hex.failureId && hex.view === 'captured' && dumpSource(hex.dump) === 'current');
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

        <div v-if="hex.failureId" class="hex-toolbar-group">
          <span class="hex-lbl">看哪份字节</span>
          <button type="button" class="btn-sm" :class="{ primary: hex.view === 'captured' }" data-act="hex-view-captured" :aria-pressed="hex.view === 'captured' ? 'true' : 'false'" @click="hex.setView('captured')">失败时保存的字节</button>
          <button type="button" class="btn-sm" :class="{ primary: hex.view === 'current' }" data-act="hex-view-current" :aria-pressed="hex.view === 'current' ? 'true' : 'false'" @click="hex.setView('current')">当前文件</button>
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
        <div v-if="hex.dump.diag_code" class="hex-diag-code" data-hex-diag="">{{ hex.dump.diag_code }}</div>
        <div v-if="displayReason" class="hex-err-banner">
          <strong>错误信息：</strong>{{ displayReason }}
        </div>

        <div class="hex-meta-grid">
          <div class="hex-kv hex-kv-wide"><span class="k">数据来源</span><span class="v" :class="{ 'hex-src-fallback': srcFallback }" data-hex-source="">{{ srcText }}</span></div>
          <div v-if="hex.dump.note" class="hex-kv hex-kv-wide"><span class="k">说明</span><span class="v">{{ hex.dump.note }}</span></div>
          <div class="hex-kv"><span class="k">文件</span><span class="v">{{ hex.dump.file_name }} ({{ hex.dump.file_size }} B)</span></div>
          <div class="hex-kv"><span class="k">物理页</span><span class="v">{{ pageLabel }}</span></div>
          <div class="hex-kv"><span class="k">页大小</span><span class="v">{{ hex.dump.page_size_bytes }} B ({{ hex.dump.page_size_words ?? '坏' }} words)<span v-if="hex.dump.page_size_assumed" class="hex-assumed"> 按2048推算</span></span></div>
          <div class="hex-kv"><span class="k">偏移范围</span><span class="v">{{ rangeLabel }}</span></div>
          <div class="hex-kv"><span class="k">页类型(BE)</span><span class="v">{{ pageTypeLabel }}</span></div>
          <div class="hex-kv"><span class="k">前 4 字(BE)</span><span class="v">{{ hex.dump.first_words_be.join(' ') || '—' }}</span></div>
          <div class="hex-kv hex-kv-wide"><span class="k">分片 SHA256</span><span class="v">{{ hex.dump.slice_sha256 }}</span></div>
        </div>

        <div v-if="hex.dump.header_fields?.length" class="hex-fields" data-hex-fields="">
          <div v-for="f in hex.dump.header_fields" :key="f.rel + f.name" class="hex-field-row">
            <span class="hex-field-rel">{{ f.rel }}</span>
            <span class="hex-field-name">{{ f.name }}</span>
            <span class="hex-field-val">{{ f.value_hex }} ({{ f.value }})</span>
            <span v-if="f.note" class="hex-field-note">{{ f.note }}</span>
          </div>
        </div>

        <div v-if="hex.dump.highlights?.length" class="hex-marks" data-hex-marks="">
          <div v-for="h in hex.dump.highlights" :key="h.offset + ':' + h.len" class="hex-mark-row">
            <strong>! {{ markLabel(h) }}</strong> {{ h.why }}
          </div>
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
