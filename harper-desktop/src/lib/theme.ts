// PROTOTYPE: fork-only dark mode for the editor and Settings windows (EVA-151).

const DARK_QUERY = '(prefers-color-scheme: dark)';

/**
 * Keep the `dark` class on `root` in sync with the system appearance, also when it changes
 * while the app runs. The shared `components` and `harper-editor` packages and the Settings
 * styles select their dark colors from this class. Returns a function that stops following.
 */
export function followSystemAppearance(root: HTMLElement = document.documentElement): () => void {
	const query = window.matchMedia(DARK_QUERY);
	const apply = () => root.classList.toggle('dark', query.matches);

	apply();
	query.addEventListener('change', apply);

	return () => query.removeEventListener('change', apply);
}
