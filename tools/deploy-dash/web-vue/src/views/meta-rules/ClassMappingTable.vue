<script setup lang="ts">
import { computed, reactive, ref } from 'vue';
import { useMetaRulesStore, type ClassWithAttrsItem, type CodebookAttrRule, type IdePreSymPolicy } from '../../stores/metaRulesStore';

const store = useMetaRulesStore();
const editingClass = ref(false);
const clsForm = reactive<{
  internalCode: string;
  internalName: string;
  datacenterCode: string;
  datacenterName: string;
  idePreSym: IdePreSymPolicy;
}>({
  internalCode: '',
  internalName: '',
  datacenterCode: '',
  datacenterName: '',
  idePreSym: 'equals'
});

const editingAttrFor = ref('');
const attrForm = reactive({
  attrCode: '',
  internalAttrName: '',
  datacenterAttrCode: '',
  datacenterAttrName: '',
  sheetName: ''
});

const totalPages = computed(() => Math.max(1, Math.ceil((store.classTotal || 0) / store.classLimit)));

function openAddClass(): void {
  editingClass.value = true;
  clsForm.internalCode = '';
  clsForm.internalName = '';
  clsForm.datacenterCode = '';
  clsForm.datacenterName = '';
  clsForm.idePreSym = 'equals';
}

function openEditClass(item: ClassWithAttrsItem): void {
  const c = item.classRule;
  editingClass.value = true;
  clsForm.internalCode = c.internalCode;
  clsForm.internalName = c.internalName;
  clsForm.datacenterCode = c.datacenterCode;
  clsForm.datacenterName = c.datacenterName;
  clsForm.idePreSym = c.idePreSym;
}

async function saveClass(): Promise<void> {
  const code = clsForm.internalCode.trim();
  const dc = clsForm.datacenterCode.trim();
  if (!code || !dc) return;
  const ok = await store.upsertClass(code, {
    internalName: clsForm.internalName.trim(),
    datacenterCode: dc,
    datacenterName: clsForm.datacenterName.trim(),
    idePreSym: clsForm.idePreSym
  });
  if (ok) editingClass.value = false;
}

function toggleExpand(code: string): void {
  store.expandedClass = store.expandedClass === code ? '' : code;
  editingAttrFor.value = '';
}

function openAddAttr(classCode: string): void {
  store.expandedClass = classCode;
  editingAttrFor.value = classCode;
  attrForm.attrCode = '';
  attrForm.internalAttrName = '';
  attrForm.datacenterAttrCode = '';
  attrForm.datacenterAttrName = '';
  attrForm.sheetName = '';
}

function openEditAttr(classCode: string, attr: CodebookAttrRule): void {
  editingAttrFor.value = classCode;
  attrForm.attrCode = attr.internalAttrCode;
  attrForm.internalAttrName = attr.internalAttrName;
  attrForm.datacenterAttrCode = attr.datacenterAttrCode;
  attrForm.datacenterAttrName = attr.datacenterAttrName;
  attrForm.sheetName = attr.sheetName || '';
}

async function saveAttr(): Promise<void> {
  const cls = editingAttrFor.value;
  const attr = attrForm.attrCode.trim();
  const dc = attrForm.datacenterAttrCode.trim();
  if (!cls || !attr || !dc) return;
  const ok = await store.upsertAttr(cls, attr, {
    internalAttrName: attrForm.internalAttrName.trim(),
    datacenterAttrCode: dc,
    datacenterAttrName: attrForm.datacenterAttrName.trim(),
    sheetName: attrForm.sheetName.trim() || null
  });
  if (ok) editingAttrFor.value = '';
}
</script>

<template>
  <div>
    <div class="mr-toolbar">
      <div class="mr-search">
        <input id="mr-class-search" v-model="store.classQuery" type="search" placeholder="搜索内部类 / 中文名 / 数据中心编码…" @keydown.enter="store.loadClasses(1)">
      </div>
      <button id="btn-mr-class-search" type="button" class="btn-sm" @click="store.loadClasses(1)">查询</button>
      <span class="card-note">共 {{ store.classTotal }} 个对象类</span>
      <div class="db-spacer"></div>
      <button id="btn-mr-add-class" type="button" class="btn-sm primary" :disabled="!store.selectedSetId" @click="openAddClass">+ 新增类目</button>
    </div>

    <form v-if="editingClass" id="mr-class-form" class="mr-form" @submit.prevent="saveClass">
      <div class="mr-field">
        <label for="mr-cls-code">内部类编码</label>
        <input id="mr-cls-code" v-model="clsForm.internalCode" type="text" placeholder="如 EQUI / PUMP" required>
      </div>
      <div class="mr-field">
        <label for="mr-cls-name">内部中文名</label>
        <input id="mr-cls-name" v-model="clsForm.internalName" type="text" placeholder="如 设备">
      </div>
      <div class="mr-field">
        <label for="mr-cls-dc-code">数据中心类编码</label>
        <input id="mr-cls-dc-code" v-model="clsForm.datacenterCode" type="text" placeholder="如 PE_EQU" required>
      </div>
      <div class="mr-field">
        <label for="mr-cls-dc-name">数据中心中文名</label>
        <input id="mr-cls-dc-name" v-model="clsForm.datacenterName" type="text" placeholder="如 设备">
      </div>
      <div class="mr-field">
        <label for="mr-cls-pre">IDE_PRE_SYM 前缀策略</label>
        <div class="select-wrap">
          <select id="mr-cls-pre" v-model="clsForm.idePreSym">
            <option value="equals">= (常规)</option>
            <option value="plus_plus">++ (结构/支吊架旧类)</option>
            <option value="skip_inject">不注入 (MGMT_THR_DIM_MOD)</option>
          </select>
        </div>
      </div>
      <button id="btn-mr-cls-save" type="submit" class="btn-sm primary">保存类目</button>
      <button id="btn-mr-cls-cancel" type="button" class="btn-sm ghost" @click="editingClass = false">取消</button>
    </form>

    <div class="table-scroll mr-table-scroll">
      <table class="data-table">
        <thead>
          <tr><th>内部类编码</th><th>内部名称</th><th>数据中心类编码</th><th>数据中心名称</th><th>前缀</th><th class="num">属性数</th><th></th></tr>
        </thead>
        <tbody id="mr-classes-tbody">
          <template v-for="item in store.classes" :key="item.classRule.internalCode">
            <tr :data-cls="item.classRule.internalCode">
              <td class="cell-mono">{{ item.classRule.internalCode }}</td>
              <td>{{ item.classRule.internalName || '—' }}</td>
              <td class="cell-mono">{{ item.classRule.datacenterCode }}</td>
              <td>{{ item.classRule.datacenterName || '—' }}</td>
              <td class="cell-mono">{{ item.classRule.idePreSym }}</td>
              <td class="num">{{ item.attributes.length }}</td>
              <td class="col-act">
                <span class="mr-actions">
                  <button type="button" class="btn-sm ghost" data-act="mr-expand" @click="toggleExpand(item.classRule.internalCode)">
                    {{ store.expandedClass === item.classRule.internalCode ? '收起属性' : '属性明细' }}
                  </button>
                  <button type="button" class="btn-sm ghost" @click="openEditClass(item)">编辑</button>
                  <button type="button" class="btn-sm danger" @click="store.deleteClass(item.classRule.internalCode)">删除</button>
                </span>
              </td>
            </tr>
            <tr v-if="store.expandedClass === item.classRule.internalCode" class="mr-subrow">
              <td colspan="7">
                <div class="mr-attr-box">
                  <div class="mr-attr-head">
                    <b>{{ item.classRule.internalCode }} → {{ item.classRule.datacenterCode }} 属性映射（{{ item.attributes.length }}）</b>
                    <button id="btn-mr-add-attr" type="button" class="btn-sm" @click="openAddAttr(item.classRule.internalCode)">+ 新增属性</button>
                  </div>
                  <form v-if="editingAttrFor === item.classRule.internalCode" id="mr-attr-form" class="mr-form" @submit.prevent="saveAttr">
                    <div class="mr-field">
                      <label for="mr-attr-code">内部属性编码</label>
                      <input id="mr-attr-code" v-model="attrForm.attrCode" type="text" placeholder="如 NAME / PBOR" required>
                    </div>
                    <div class="mr-field">
                      <label for="mr-attr-name">内部属性名</label>
                      <input id="mr-attr-name" v-model="attrForm.internalAttrName" type="text" placeholder="如 位号">
                    </div>
                    <div class="mr-field">
                      <label for="mr-attr-dc-code">数据中心属性编码</label>
                      <input id="mr-attr-dc-code" v-model="attrForm.datacenterAttrCode" type="text" placeholder="如 ID / NOM_DIA" required>
                    </div>
                    <div class="mr-field">
                      <label for="mr-attr-dc-name">数据中心属性名</label>
                      <input id="mr-attr-dc-name" v-model="attrForm.datacenterAttrName" type="text" placeholder="如 标识">
                    </div>
                    <button id="btn-mr-attr-save" type="submit" class="btn-sm primary">保存属性</button>
                    <button id="btn-mr-attr-cancel" type="button" class="btn-sm ghost" @click="editingAttrFor = ''">取消</button>
                  </form>
                  <table class="data-table">
                    <thead><tr><th>内部属性</th><th>内部中文名</th><th>数据中心属性</th><th>数据中心中文名</th><th>Sheet</th><th></th></tr></thead>
                    <tbody>
                      <tr v-for="a in item.attributes" :key="a.internalAttrCode">
                        <td class="cell-mono">{{ a.internalAttrCode }}</td>
                        <td>{{ a.internalAttrName || '—' }}</td>
                        <td class="cell-mono">{{ a.datacenterAttrCode }}</td>
                        <td>{{ a.datacenterAttrName || '—' }}</td>
                        <td class="cell-muted">{{ a.sheetName || '—' }}</td>
                        <td class="col-act">
                          <span class="mr-actions">
                            <button type="button" class="btn-sm ghost" @click="openEditAttr(item.classRule.internalCode, a)">编辑</button>
                            <button type="button" class="btn-sm danger" @click="store.deleteAttr(item.classRule.internalCode, a.internalAttrCode)">删除</button>
                          </span>
                        </td>
                      </tr>
                      <tr v-if="!item.attributes.length"><td colspan="6" class="empty-cell">暂无属性映射</td></tr>
                    </tbody>
                  </table>
                </div>
              </td>
            </tr>
          </template>
          <tr v-if="!store.classes.length"><td colspan="7" class="empty-cell">{{ store.loading ? '正在加载…' : '暂无类目规则' }}</td></tr>
        </tbody>
      </table>
    </div>

    <div class="mr-pager">
      <span class="card-note">第 {{ store.classPage }} / {{ totalPages }} 页</span>
      <button id="btn-mr-page-prev" type="button" class="btn-sm" :disabled="store.classPage <= 1" @click="store.loadClasses(store.classPage - 1)">上一页</button>
      <button id="btn-mr-page-next" type="button" class="btn-sm" :disabled="store.classPage >= totalPages" @click="store.loadClasses(store.classPage + 1)">下一页</button>
    </div>
  </div>
</template>
