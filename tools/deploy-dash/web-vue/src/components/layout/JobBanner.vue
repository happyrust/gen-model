<script setup lang="ts">
// 进行中的任务横幅。M1 只放好位置和标记，内容在 M2 由 jobsStore 接上。
</script>

<template>
  <div id="job-banner" class="banner hidden" role="status">
    <span class="spin" aria-hidden="true"></span>
    <strong id="job-title"></strong>
    <span id="job-detail" class="banner-detail"></span>
    <span id="job-bar" class="banner-bar hidden"><span id="job-bar-fill"></span></span>
    <span id="job-elapsed" class="banner-time"></span>
  </div>
</template>
