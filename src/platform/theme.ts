import type { ThemeMode } from './appearance-types'

/** Apply only the Celestial theme and brand hue; no store, background or platform access. */
export function applyTheme(theme: ThemeMode, hue: number, systemDark: boolean): void {
	const dark = theme === 'customdark' || (theme === 'system' && systemDark)
	const html = document.documentElement
	html.classList.remove('dark-mode', 'light-mode', 'customdark-mode', 'customlight-mode')
	html.classList.add(dark ? 'customdark-mode' : 'customlight-mode')
	html.style.setProperty('--brand-hue', String(hue))
	html.style.colorScheme = dark ? 'dark' : 'light'
	document.querySelector('meta[name="color-scheme"]')?.setAttribute('content', dark ? 'dark' : 'light')
}
