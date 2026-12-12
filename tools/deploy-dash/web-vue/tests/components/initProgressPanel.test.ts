import { mount, type VueWrapper } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { nextTick } from 'vue';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useDbnumsStore } from '../../src/stores/dbnumsStore';
import { useHexStore } from '../../src/stores/hexStore';
import { useStatusStore } from '../../src/stores/statusStore';
import DbnumsView from '../../src/views/dbnums/DbnumsView.vue';

let mounted: VueWrapper[] = [];

beforeEach(() => {
  localStorage.clear();
  vi.stubGlobal('fetch', async () => new Promise(() => undefined));
});

afterEach(() => {
  for (const w of mounted) w.unmount();
  mounted = [];
  vi.unstubAllGlobals();
});

function open() {
  const pinia = createPinia();
  setActivePinia(pinia);
  const w = mount(DbnumsView, { attachTo: document.body, global: { plugins: [pinia] } });
  mounted.push(w);
  return { w, db: useDbnumsStore(), hex: useHexStore(), status: useStatusStore() };
}

describe('InitProgressPanel 组件', () => {
  it('部分完成时标黄、显示计数、支持筛选「仅异常」并跳转查看 Hex', async () => {
    const { w, db, hex } = open();
    const openSpy = vi.spyOn(hex, 'openHex').mockImplementation(async () => undefined);
    db.initJob = {
      id: 9,
      kind: 'init',
      state: 'done',
      exit_code: 7,
      message: '部分完成：成功 1 个，跳过异常 1 个',
      init: {
        outcome: 'partial',
        total: 2,
        succeeded: 1,
        already_initialized: 0,
        partial: 0,
        failed: 1,
        blocked: 0,
        skipped_by_user: 0,
        cancelled: 0,
        running: 0,
        queued: 0,
        pending: 0,
        entries: [
          { dbnum: 7997, name: '/OK', state: 'succeeded', pieces: 50, elapsed_ms: 1200 },
          { dbnum: 8000, name: '/BAD', state: 'failed', stage: 'data_ingest', task_id: 't-8000', failure_id: 'bf-1', error: '解析失败' }
        ]
      }
    };
    await nextTick();

    const panel = w.find('#init-prog-panel');
    expect(panel.exists()).toBe(true);
    expect(panel.classes()).toContain('is-partial');
    expect(panel.text()).toContain('部分完成');
    expect(panel.text()).toContain('2 / 2（100%）');
    expect(panel.text()).toContain('成功 1');
    expect(panel.text()).toContain('失败跳过 1');
    expect(panel.text()).toContain('仅重试异常库 (1)');

    db.initFilter = 'issues';
    await nextTick();
    const rows = panel.findAll('tbody tr');
    expect(rows).toHaveLength(1);
    expect(rows[0].text()).toContain('8000');
    expect(rows[0].text()).toContain('bf-1');

    await rows[0].find('button.link-btn').trigger('click');
    expect(openSpy).toHaveBeenCalledWith({ dbnum: 8000, errorReason: '解析失败', failureId: 'bf-1' });
  });

  it('模型根没生成成的一行不显示查看 Hex——那和库文件字节无关', async () => {
    const { w, db } = open();
    db.initJob = {
      id: 11,
      kind: 'init',
      state: 'done',
      exit_code: 7,
      message: '部分完成：成功 0 个，跳过异常 1 个',
      init: {
        outcome: 'partial',
        total: 1,
        succeeded: 0,
        already_initialized: 0,
        partial: 0,
        failed: 1,
        blocked: 0,
        skipped_by_user: 0,
        cancelled: 0,
        running: 0,
        queued: 0,
        pending: 0,
        entries: [
          {
            dbnum: 30511,
            name: '/JE',
            state: 'failed',
            stage: 'model_ingest',
            task_id: 't-30511',
            error: '2 根没生成成：24384/7（EQUI）：manifold boolean failed'
          }
        ]
      }
    };
    await nextTick();
    const row = w.find('#init-prog-panel tbody tr');
    expect(row.text()).toContain('根没生成成');
    expect(row.find('button.link-btn').exists()).toBe(false);
  });
  it('运行中停滞时展示告警条与跳过、取消按钮', async () => {
    const { w, db } = open();
    db.initJob = {
      id: 10,
      kind: 'init',
      state: 'running',
      init: {
        outcome: 'running',
        total: 2,
        succeeded: 0,
        already_initialized: 0,
        partial: 0,
        failed: 0,
        blocked: 0,
        skipped_by_user: 0,
        cancelled: 0,
        running: 1,
        queued: 0,
        pending: 1,
        current_dbnum: 8001,
        current_stage: '模型生成',
        stalled_secs: 185,
        entries: [
          { dbnum: 8001, name: '/BIG', state: 'running', task_id: 't-8001' },
          { dbnum: 8002, name: '/NEXT', state: 'pending' }
        ]
      }
    };
    await nextTick();

    const panel = w.find('#init-prog-panel');
    expect(panel.find('.ip-stall').text()).toContain('已连续 185 秒无进度推进');
    expect(panel.find('#init-prog-skip').exists()).toBe(true);
    expect(panel.find('#init-prog-cancel').exists()).toBe(true);
  });

  it('clockOffset 为 0 时，运行中卡片已用时间仍每秒推进且结束后释放定时器', async () => {
    vi.useFakeTimers();
    try {
      vi.setSystemTime(new Date('2026-12-09T02:00:05.000Z'));
      const { w, db, status } = open();
      expect(status.clockOffset).toBe(0);
      status.lastStatus = {
        jobs_summary: {
          rows: [
            {
              dbnum: 8001,
              task_id: 't-8001',
              state: 'running',
              progress: { stage: 'model_gen', started_at: '2026-12-09T02:00:00.000Z' }
            }
          ]
        }
      };
      db.initJob = {
        id: 11,
        kind: 'init',
        state: 'running',
        init: {
          outcome: 'running',
          total: 1,
          succeeded: 0,
          already_initialized: 0,
          partial: 0,
          failed: 0,
          blocked: 0,
          skipped_by_user: 0,
          cancelled: 0,
          running: 1,
          queued: 0,
          pending: 0,
          current_dbnum: 8001,
          entries: [{ dbnum: 8001, name: '/BIG', state: 'running', task_id: 't-8001' }]
        }
      };
      await nextTick();
      const box = w.find('#init-prog-panel .ip-running-box');
      expect(box.text()).toContain('已用 0:05');

      await vi.advanceTimersByTimeAsync(5000);
      await nextTick();
      expect(box.text()).toContain('已用 0:10');

      db.initJob = {
        ...db.initJob,
        state: 'done',
        init: { ...db.initJob.init, outcome: 'succeeded', succeeded: 1, running: 0, current_dbnum: null }
      };
      await nextTick();
      expect(vi.getTimerCount()).toBe(0);
    } finally {
      vi.useRealTimers();
    }
  });
});
