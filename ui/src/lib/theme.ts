// Light or dark: the setting (config.appearance), "auto" following the system; ?theme=light|dark
// overrides both (screenshots).
import type { Appearance } from './protocol.ts';

const root = document.documentElement;
const forced = new URLSearchParams(location.search).get('theme');
const system = matchMedia('(prefers-color-scheme: dark)');
let chosen: Appearance = 'auto';

function apply() {
	const auto = system.matches ? 'dark' : 'light';
	root.dataset.theme = forced ?? (chosen === 'light' || chosen === 'dark' ? chosen : auto);
}

/** Follows the system from now on, unless the setting says otherwise. */
export function watchTheme() {
	apply();
	system.addEventListener('change', apply);
}

export function setAppearance(appearance: Appearance | undefined) {
	chosen = appearance ?? 'auto';
	apply();
}
