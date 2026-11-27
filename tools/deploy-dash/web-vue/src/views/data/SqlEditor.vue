<script setup lang="ts">
// SurrealQL 编辑器（ADR-109）：把 sqlEditor.ts 里的 CodeMirror 接到 v-model 上。编辑器自己管内容，外面改了才写回去。
import { onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { createSqlEditor, type SqlEditor } from './sqlEditor';

const props = withDefaults(defineProps<{
  modelValue: string;
  label: string;
  /** 补全时给的名字（本库的表名） */
  words?: string[];
  /** 语法错误的位置；null 不标 */
  errorAt?: number | null;
  placeholder?: string;
}>(), { words: () => [], errorAt: null, placeholder: '' });
const emit = defineEmits<{ 'update:modelValue': [value: string]; run: [text: string, selectionOnly: boolean] }>();

const host = ref<HTMLElement | null>(null);
let editor: SqlEditor | null = null;

onMounted(() => {
  if (!host.value) return;
  editor = createSqlEditor(host.value, {
    doc: props.modelValue,
    placeholder: props.placeholder,
    onChange: (doc) => emit('update:modelValue', doc),
    onRun: (text, selectionOnly) => emit('run', text, selectionOnly),
    words: () => props.words
  });
  if (props.errorAt !== null) editor.markError(props.errorAt);
});
onBeforeUnmount(() => {
  if (editor) editor.destroy();
  editor = null;
});
watch(() => props.modelValue, (v) => { if (editor && v !== editor.getDoc()) editor.setDoc(v); });
watch(() => props.errorAt, (at) => { if (editor) editor.markError(at); });

defineExpose({
  /** 选中的文字；没选中是 '' */
  selection: (): string => (editor ? editor.getSelection() : ''),
  focus: (): void => { if (editor) editor.focus(); }
});
</script>

<template>
  <div ref="host" class="db-editor" role="group" :aria-label="label" />
</template>
