<script setup lang="ts">
// 单进程多窗口（2026-08-31 单窗口化）：overlay（截图主界面，功能条内嵌于
// overlay 顶部）+ settings，按窗口 label 路由；selector 独立窗口已废弃
import OverlayWindow from "./windows/OverlayWindow.vue";
import SettingsWindow from "./windows/SettingsWindow.vue";
import { useWindowKind } from "./composables/windowKind";

const kind = useWindowKind();
</script>

<template>
  <OverlayWindow v-if="kind === 'overlay'" />
  <SettingsWindow v-else-if="kind === 'settings'" />
  <div v-else class="unknown-window">未知窗口：{{ kind }}</div>
</template>

<style scoped>
.unknown-window {
  color: var(--nahida-ink-soft);
  padding: 16px;
}
</style>
