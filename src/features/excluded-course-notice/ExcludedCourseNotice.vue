<script setup lang="ts">
import { nextTick, onMounted, onUnmounted, ref } from 'vue'
import { invoke, isTauri } from '@tauri-apps/api/core'
import NewModal from '@/vendor/celestial/ui/components/modal/NewModal.vue'
import Button from '@/vendor/celestial/ui/components/base/buttons/Button.vue'
import { applyTheme } from '@/platform/theme'
import type { ThemeMode } from '@/platform/appearance-types'

interface NoticePayload {
	generation: number
	subjectName: string
	theme: ThemeMode
	hue: number
	scalePercent: number
}

const params = new URLSearchParams(window.location.search)
const native = isTauri()
const demo = import.meta.env.DEV && !native && params.get('preview') === '1'
const modal = ref<InstanceType<typeof NewModal> | null>(null)
const payload = ref<NoticePayload | null>(null)
const error = ref('')
const busy = ref(false)
const ready = ref(false)
const closed = ref(false)
const systemQuery = matchMedia('(prefers-color-scheme: dark)')
let disposed = false
let stopWaitingForLayout: (() => void) | undefined

function updateTheme(): void {
	applyTheme(payload.value?.theme ?? 'customdark', payload.value?.hue ?? 38, systemQuery.matches)
}

function validatePayload(value: NoticePayload): void {
	if (!value || !Number.isSafeInteger(value.generation) || value.generation < 0
		|| typeof value.subjectName !== 'string' || !value.subjectName.trim()
		|| !['customdark', 'customlight', 'system'].includes(value.theme)
		|| !Number.isFinite(value.hue) || value.hue < 0 || value.hue > 360
		|| !Number.isInteger(value.scalePercent) || value.scalePercent < 75 || value.scalePercent > 200) {
		throw new Error('宿主返回的提示数据无效')
	}
}

function matchesGeneration(generation: number): boolean {
	const raw = params.get('generation')
	// Reject numbers that JS cannot represent exactly rather than ready/confirm a rounded token.
	return raw !== null && /^\d{1,20}$/.test(raw) && BigInt(raw) === BigInt(generation)
}

/** NewModal teleports to body and becomes visible asynchronously; wait for its real layout. */
function waitForModalLayout(): Promise<void> {
	return new Promise((resolve, reject) => {
		const observer = new MutationObserver(check)
		function finish(): void { observer.disconnect(); stopWaitingForLayout = undefined }
		function check(): void {
			const body = document.querySelector<HTMLElement>('.vault-excluded-course-notice .modal-container.shown .modal-body')
			if (!body) return
			const bounds = body.getBoundingClientRect()
			if (bounds.width <= 0 || bounds.height <= 0) return
			finish()
			resolve()
		}
		stopWaitingForLayout = () => { finish(); reject(new Error('提示页面已卸载')) }
		observer.observe(document.body, { subtree: true, childList: true, attributes: true, attributeFilter: ['class', 'style'] })
		check()
	})
}

async function initialize(): Promise<void> {
	try {
		if (demo) {
			const theme = params.get('theme') ?? 'customdark'
			const fixture = { generation: 0, subjectName: '体育', theme: theme as ThemeMode,
				hue: Number(params.get('hue') ?? 38), scalePercent: Number(params.get('scale') ?? 100) }
			validatePayload(fixture)
			payload.value = fixture
			// 只缩放演示卡片，避免根节点缩放扩大移动浏览器的布局视口。
			document.body.style.setProperty('--notice-demo-scale', String(fixture.scalePercent / 100))
		} else {
			if (!native) throw new Error('提示需要 Tauri 宿主；浏览器演示请显式添加 preview=1')
			const value = await invoke<NoticePayload>('excluded_notice_init')
			if (disposed) return
			validatePayload(value)
			if (!matchesGeneration(value.generation)) throw new Error('提示代次已变化，拒绝显示旧页面')
			payload.value = value
		}
		if (disposed) return
		updateTheme()
		await nextTick()
		await waitForModalLayout()
		await document.fonts.ready
		await nextTick()
		if (disposed) return
		// Force final text/font layout before Rust measures, scales and shows the window.
		document.querySelector('.vault-excluded-course-notice .modal-body')?.getBoundingClientRect()
		if (!demo) {
			if (!payload.value || !matchesGeneration(payload.value.generation)) throw new Error('提示代次不匹配')
			await invoke('excluded_notice_ready', { generation: payload.value.generation })
		}
		if (!disposed) ready.value = true
	} catch (failure) {
		if (disposed) return
		payload.value = null
		error.value = `提示无法加载：${String(failure)}`
		console.error(error.value)
	}
}

async function confirm(): Promise<void> {
	if (!ready.value || !payload.value || busy.value) return
	if (demo) { modal.value?.hide(); closed.value = true; return }
	busy.value = true
	try {
		if (!matchesGeneration(payload.value.generation)) throw new Error('提示代次不匹配')
		await invoke('excluded_notice_confirm', { generation: payload.value.generation })
		// Do not simulate native dismissal; the host owns window destruction and the 5s timeout.
	} catch (failure) {
		error.value = `关闭提示失败：${String(failure)}`
		console.error(error.value)
	} finally { busy.value = false }
}

onMounted(() => {
	updateTheme()
	systemQuery.addEventListener('change', updateTheme)
	modal.value?.show()
	void initialize()
})
onUnmounted(() => {
	disposed = true
	stopWaitingForLayout?.()
	systemQuery.removeEventListener('change', updateTheme)
})
</script>

<template>
	<NewModal ref="modal" header="文件收集提示" :closable="false" :close-on-esc="false"
		:close-on-click-outside="false" :focus-on-show="false" :restore-focus="false" :noblur="true">
		<p v-if="demo" class="vault-notice-demo">仅浏览器演示 · 非真实监测提示，不自动计时</p>
		<p v-if="payload" class="vault-notice-message">当前{{ payload.subjectName }}课，已关闭文件收集，请放心打开文件</p>
		<p v-if="error" class="vault-file-error" role="alert">{{ error }}</p>
		<template #actions>
			<div class="vault-notice-actions"><Button type="colored" color="brand" :disabled="!ready || !payload" :loading="busy" @click="confirm">确定</Button></div>
		</template>
	</NewModal>
	<p v-if="demo && closed" class="vault-notice-demo">演示提示已关闭，刷新页面可重新查看。</p>
</template>

<style lang="scss">
/* Auxiliary-window overrides only: retain the original Celestial card/button, no backdrop or gutter. */
body.vault-excluded-course-notice {
	background: var(--color-raised-bg);
	.modal-overlay, .tauri-overlay { display: none !important; }
	.modal-container { inset: 0; transform: none !important; transition: none !important; }
	.modal-container > .modal-body {
		position: relative;
		zoom: var(--notice-demo-scale, 1);
		width: 100% !important;
		height: 100%;
		max-width: none;
		max-height: 100%;
		box-sizing: border-box;
		scale: 1 !important;
		transition: none !important;
		box-shadow: none;
	}
	.modal-body > [data-tauri-drag-region] { padding: .75rem 1.25rem; }
	.modal-body > [data-tauri-drag-region] span { font-size: 1.125rem; line-height: 1.4; }
	[data-modal-content] { flex: 1; padding: .5rem 1.25rem; }
	.modal-body > :last-child { padding: .75rem 1.25rem; }
	.vault-notice-message { margin: 0; line-height: 1.6; color: var(--color-contrast); overflow-wrap: anywhere; }
	.vault-notice-demo { margin: 0 0 .75rem; color: var(--color-orange); font-size: .75rem; }
	.vault-notice-actions { display: flex; justify-content: flex-end; }
}
</style>
