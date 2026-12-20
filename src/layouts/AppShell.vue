<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { RouterView, useRoute } from 'vue-router'
import { NavButton, WindowControls, IconButton } from '@modrinth/ui'
import { HomeIcon, LibraryIcon, SettingsIcon, SquareSplitHorizontalIcon, ServerIcon, PlugIcon } from '@modrinth/assets'
import GlobalSearch from '@/components/GlobalSearch.vue'
import { useShellStore } from '@/stores/shell'
import { useVaultStore } from '@/stores/vault'
import { usePlatform } from '@/platform'

const shell = useShellStore()
const vault = useVaultStore()
const platform = usePlatform()
const route = useRoute()
const windowControlsWidth = ref(0)
const isHome = computed(() => route.name === 'home')
const nextDirection = computed(() => vault.config.app.homeDirection === 'horizontal' ? 'vertical' : 'horizontal')
const directionLabel = computed(() => nextDirection.value === 'vertical' ? '切换为上下分屏' : '切换为左右分屏')
function toggleDirection() { vault.persistApp(platform, { homeDirection: nextDirection.value }) }
function titlebarAction(event: MouseEvent, maximize = false) {
	if (platform.mode !== 'native' || event.button !== 0 || event.defaultPrevented) return
	const target = event.target
	if (!(target instanceof Element) || target.closest('[data-tauri-drag-region-exclude], button, a, input, textarea, select, [role="button"], [contenteditable]')) return
	event.preventDefault()
	const action = maximize ? platform.window.toggleMaximize() : platform.window.startDragging()
	void action.catch(failure => { vault.error = `窗口拖动或还原失败：${String(failure)}` })
}
function titlebarPointerDown(event: PointerEvent) {
	// 鼠标保留 mousedown 的双击计数；触摸/笔直接启动，阻止重复的兼容鼠标事件。
	if (event.pointerType !== 'mouse' && event.isPrimary) titlebarAction(event)
}
function titlebarMouseDown(event: MouseEvent) {
	if (event.detail === 1 || event.detail === 2) titlebarAction(event, event.detail === 2)
}
watch(() => route.name, name => {
	vault.targetContext = name === 'library' ? 'library' : 'home'
	if (platform.mode === 'native') {
		const target = vault.target
		const action = target ? platform.files.watch(target.path, target.identity) : platform.files.unwatch()
		void action.catch(failure => { vault.error = String(failure) })
	}
}, { immediate: true })
</script>
<template>
	<div class="vault-app vault-shell" :class="{'vault-demo-shell':platform.demo}" :style="{ '--window-controls-width': `${windowControlsWidth}px` }">
		<header class="vault-topbar" :class="{'vault-native-titlebar':platform.mode==='native'}" @pointerdown="titlebarPointerDown" @mousedown="titlebarMouseDown">
			<div class="vault-brand"><span>CelesVault</span></div>
			<div class="vault-search" data-tauri-drag-region-exclude><GlobalSearch /></div>
			<span v-if="platform.mode === 'preview'" class="vault-preview-label">{{platform.demo?'内存演示':'浏览器预览'}}</span>
			<div v-if="isHome" class="vault-direction" data-tauri-drag-region-exclude><IconButton :label="directionLabel" :title="directionLabel" type="quiet" @click="toggleDirection"><SquareSplitHorizontalIcon :class="{ 'rotate-90': nextDirection === 'vertical' }" /></IconButton></div>
			<WindowControls :show-controls="platform.mode==='native'" @width-change="windowControlsWidth = $event" @window-error="vault.error = `窗口状态读取失败：${String($event)}`" />
		</header>
		<nav class="vault-navigation" aria-label="主要导航"><NavButton v-tooltip.right="'主页'" to="/" :is-primary="current => current.path === '/'" aria-label="主页"><HomeIcon /></NavButton><NavButton v-tooltip.right="'库'" to="/library" :is-primary="current => current.path === '/library'" aria-label="库"><LibraryIcon /></NavButton><hr class="vault-navigation-divider" />
			<div class="vault-drive-navigation"><NavButton v-for="drive in vault.drives" :key="drive.identity" v-tooltip.right="drive.name" :to="() => vault.browse(platform, drive.root)" :aria-label="drive.name"><component :is="drive.isUsb ? PlugIcon : ServerIcon" /></NavButton><span v-if="!vault.drives.length" v-tooltip.right="platform.mode === 'preview' ? '浏览器不读取驱动器' : '没有可浏览的驱动器'"><NavButton :to="() => {}" :disabled="true" aria-label="没有可浏览的驱动器"><ServerIcon /></NavButton></span></div>
			<div class="vault-nav-bottom"><NavButton v-tooltip.right="'设置'" :to="() => { shell.settingsOpen = true }" aria-label="设置"><SettingsIcon /></NavButton></div>
		</nav>
		<main class="vault-content"><div v-if="platform.demo" class="vault-demo-banner" role="note">内存演示 · 非真实资料 · 所有操作刷新后重置</div><div class="vault-route-content"><span class="sr-only" role="status">{{ shell.statusMessage || vault.error }}</span><RouterView v-slot="{ Component }"><KeepAlive><component :is="Component" /></KeepAlive></RouterView></div></main>
	</div>
</template>
