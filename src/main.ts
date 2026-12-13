import { createApp } from 'vue'
import FloatingVue from 'floating-vue'
import 'floating-vue/dist/style.css'
import 'overlayscrollbars/styles/overlayscrollbars.css'
import '@/styles/app.scss'

async function mount() {
	const teleports = document.createElement('div')
	teleports.id = 'teleports'
	document.body.append(teleports)
	// Resolve auxiliary windows before importing any main-app services or stores.
	if (new URLSearchParams(window.location.search).get('window') === 'excluded-course-notice') {
		document.body.classList.add('vault-excluded-course-notice')
		const { default: Notice } = await import('./features/excluded-course-notice/ExcludedCourseNotice.vue')
		createApp(Notice).use(FloatingVue).mount('#app')
		return
	}
	const [{ default: App }, { router }, { createPlatform, platformKey }, { createPinia }] = await Promise.all([
		import('./App.vue'), import('./router'), import('./platform'), import('pinia'),
	])
	const platform = await createPlatform()
	document.documentElement.classList.toggle('vault-demo-mode', platform.demo === true)
	const app = createApp(App)
	app.use(createPinia()).use(router).use(FloatingVue)
	app.provide(platformKey, platform)
	app.mount('#app')
}

mount().catch(error => {
	const root = document.getElementById('app')
	if (root) {
		root.style.padding = '2rem'
		root.textContent = `CelesVault 无法启动：${error instanceof Error ? error.message : String(error)}`
	}
	console.error(error)
})
