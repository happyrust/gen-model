<script setup lang="ts">
import { reactive, ref } from 'vue';
import { useMetaRulesStore, type NominalDiameterRule } from '../../stores/metaRulesStore';

const store = useMetaRulesStore();
const editing = ref(false);
const dnForm = reactive({
  dnIn: '',
  dnMm: '',
  preferReverse: true
});

function openAdd(): void {
  editing.value = true;
  dnForm.dnIn = '';
  dnForm.dnMm = '';
  dnForm.preferReverse = true;
}

function openEdit(row: NominalDiameterRule): void {
  editing.value = true;
  dnForm.dnIn = row.dnIn;
  dnForm.dnMm = row.dnMm;
  dnForm.preferReverse = row.preferReverse;
}

async function saveDn(): Promise<void> {
  const dnIn = dnForm.dnIn.trim();
  const dnMm = dnForm.dnMm.trim();
  if (!dnIn || !dnMm) return;
  const ok = await store.upsertNominalDiameter({
    dnIn,
    dnMm,
    preferReverse: dnForm.preferReverse
  });
  if (ok) editing.value = false;
}
</script>

<template>
  <div>
    <div class="mr-toolbar">
      <div class="mr-search">
        <input id="mr-dn-search" v-model="store.dnQuery" type="search" placeholder="筛选英寸或毫米公称直径（如 24、600、1/2）…">
      </div>
      <span class="card-note">共 {{ store.filteredDns.length }} / {{ store.nominalDiameters.length }} 条</span>
      <div class="db-spacer"></div>
      <button id="btn-mr-add-dn" type="button" class="btn-sm primary" :disabled="!store.selectedSetId" @click="openAdd">+ 新增口径</button>
    </div>

    <form v-if="editing" id="mr-dn-form" class="mr-form" @submit.prevent="saveDn">
      <div class="mr-field">
        <label for="mr-dn-in">英寸 (DN_IN)</label>
        <input id="mr-dn-in" v-model="dnForm.dnIn" type="text" placeholder="如 1/2 / 24" required>
      </div>
      <div class="mr-field">
        <label for="mr-dn-mm">毫米 (DN_MM)</label>
        <input id="mr-dn-mm" v-model="dnForm.dnMm" type="text" placeholder="如 15 / 600" required>
      </div>
      <label class="mr-inline-check" for="mr-dn-pref">
        <input id="mr-dn-pref" v-model="dnForm.preferReverse" type="checkbox"> 反向查找优先（如 600 → 24）
      </label>
      <button id="btn-mr-dn-save" type="submit" class="btn-sm primary">保存口径</button>
      <button id="btn-mr-dn-cancel" type="button" class="btn-sm ghost" @click="editing = false">取消</button>
    </form>

    <div class="table-scroll mr-table-scroll">
      <table class="data-table">
        <thead>
          <tr><th>英寸 (dnIn)</th><th>毫米 (dnMm)</th><th>反向优先</th><th></th></tr>
        </thead>
        <tbody id="mr-dn-tbody">
          <tr v-for="d in store.filteredDns" :key="d.dnIn">
            <td class="cell-mono">{{ d.dnIn }}</td>
            <td class="cell-mono">{{ d.dnMm }}</td>
            <td><span class="chip" :class="{ ok: d.preferReverse }">{{ d.preferReverse ? '优先' : '次选' }}</span></td>
            <td class="col-act">
              <span class="mr-actions">
                <button type="button" class="btn-sm ghost" @click="openEdit(d)">编辑</button>
                <button type="button" class="btn-sm danger" @click="store.deleteNominalDiameter(d.dnIn)">删除</button>
              </span>
            </td>
          </tr>
          <tr v-if="!store.filteredDns.length"><td colspan="4" class="empty-cell">暂无公称直径映射</td></tr>
        </tbody>
      </table>
    </div>
  </div>
</template>
