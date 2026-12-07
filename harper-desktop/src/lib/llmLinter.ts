import type { Lint, Linter, LintOptions } from 'harper.js';
import { Client } from './client';

/** PROTOTYPE: the rule name of LLM lints. Mirrors `harper_llm::LLM_ORIGIN_TAG` in Rust. */
const LLM_ORIGIN_TAG = 'LocalLlm';

/** A span in JavaScript string indices (UTF-16 code units). */
export interface Range {
	start: number;
	end: number;
}

type LintClass = { from_json(json: string): Lint };

let lintClassPromise: Promise<LintClass> | null = null;

/** The `Lint` class of the binary that the editor linter uses, so that the linter accepts the lints. */
function getLintClass(): Promise<LintClass> {
	lintClassPromise ??= import('harper.js/slimBinaryInlined').then(async ({ slimBinaryInlined }) => {
		// `getBinaryModule` is not in the public `BinaryModule` type, but every binary has it.
		const binary = slimBinaryInlined as unknown as {
			getBinaryModule(): Promise<{ Lint: LintClass }>;
		};
		return (await binary.getBinaryModule()).Lint;
	});

	return lintClassPromise;
}

function rangeOf(lint: Lint): Range {
	const span = lint.span();
	const range = { start: span.start, end: span.end };
	span.free();
	return range;
}

/** Same rule as `Span::overlaps_with` in harper-core. */
function overlaps(a: Range, b: Range): boolean {
	return a.start < b.end && b.start < a.end;
}

/**
 * Returns the indices of the LLM ranges that overlap none of the Harper ranges.
 * Harper's rules are more reliable, and two highlights on one word are hard to use.
 * Same rule as `merge_llm_lints` in Rust.
 */
export function nonOverlappingIndices(harperRanges: Range[], llmRanges: Range[]): number[] {
	return llmRanges.flatMap((range, index) =>
		harperRanges.some((harper) => overlaps(harper, range)) ? [] : [index],
	);
}

/** The LLM lints for `text` that Rust has now. A failure only hides the LLM lints.
 * This also runs when the AI check is off: the setting can change in the Settings window or
 * in the overlay popup, and Rust returns at once without a request in that case. */
async function llmLints(linter: Linter, text: string): Promise<Lint[]> {
	try {
		const ignoredLints = await linter.exportIgnoredLints();
		const [lints, Lint] = await Promise.all([
			Client.getEditorLlmLints(text, ignoredLints),
			getLintClass(),
		]);
		return lints.map((lint) => Lint.from_json(JSON.stringify(lint)));
	} catch (error) {
		console.error('Failed to get LLM lints', error);
		return [];
	}
}

/**
 * PROTOTYPE: adds the lints of the local LLM check to the lints of `linter`.
 *
 * The LLM check runs in Rust (see `EditorLlmCheck`). The call returns at once with the
 * lints that are ready, so Harper's own lints are not delayed. The editor lints each text
 * again every second, so the results of a background check show on a later call.
 * An LLM lint that overlaps a Harper lint is dropped, like in the overlay highlighter.
 */
export function withLlmLints(linter: Linter): Linter {
	const organizedLints = async (
		text: string,
		options?: LintOptions,
	): Promise<Record<string, Lint[]>> => {
		const [groups, llm] = await Promise.all([
			linter.organizedLints(text, options),
			llmLints(linter, text),
		]);
		const keptIndices = new Set(
			nonOverlappingIndices(Object.values(groups).flat().map(rangeOf), llm.map(rangeOf)),
		);
		const kept = llm.filter((lint, index) => {
			if (keptIndices.has(index)) return true;
			lint.free();
			return false;
		});

		return kept.length > 0 ? { ...groups, [LLM_ORIGIN_TAG]: kept } : groups;
	};

	const lint = async (text: string, options?: LintOptions): Promise<Lint[]> =>
		Object.values(await organizedLints(text, options)).flat();

	return new Proxy(linter, {
		get(target, property) {
			if (property === 'organizedLints') return organizedLints;
			if (property === 'lint') return lint;
			const value = Reflect.get(target, property, target);
			return typeof value === 'function' ? value.bind(target) : value;
		},
	});
}
