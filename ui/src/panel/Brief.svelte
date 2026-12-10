<script lang="ts">
	// The preparation ("Vorbereitung"): a briefing a separate agent run writes before or at the start
	// of the meeting, in the sections the profile asks for. It stays above the key facts for the
	// whole meeting; each section folds on its own, the whole block too.
	import Icon from '../components/Icon.svelte';
	import { send } from '../lib/bridge.svelte.ts';
	import { t } from '../lib/i18n.svelte.ts';
	import type { MeetingBrief } from '../lib/protocol.ts';
	import { links, markdown } from './attach.ts';

	let { brief, open = $bindable(true) }: { brief: MeetingBrief; open?: boolean } = $props();

	// Sections folded by the person (by heading, so a rewritten brief keeps them folded).
	let folded = $state<Record<string, boolean>>({});

	function copy() {
		const text = [brief.title, ...brief.sections.map((s) => `## ${s.heading}\n${s.body}`)].filter(Boolean).join('\n\n');
		send({ type: 'copy', text });
	}
</script>

<section class="brief" class:open data-state={brief.state} aria-label={t('panel.brief')} aria-busy={brief.state === 'preparing'}>
	<div class="head">
		<button type="button" class="toggle" aria-expanded={open} onclick={() => (open = !open)}>
			<span class="glyph"><Icon name="book" size={13} /></span>
			{t('panel.brief')}
			{#if brief.quick}<span class="quick" title={t('panel.brief.quick.title')}>{t('panel.brief.quick')}</span>{/if}
			{#if brief.state === 'preparing' || (brief.state === 'ready' && brief.activity)}<i class="spinner" aria-hidden="true"></i>{/if}
			{#if !open && brief.state === 'ready'}<span class="count">{brief.sections.length}</span>{/if}
		</button>
		{#if open && brief.state === 'ready'}
			<button type="button" class="copy" title={t('common.copy')} aria-label={t('common.copy')} onclick={copy}>
				<Icon name="copy" size={13} />
			</button>
		{/if}
	</div>
	{#if open}
		{#if brief.title}<p class="title">{brief.title}</p>{/if}
		{#if brief.state === 'preparing'}
			<p class="activity">{brief.activity ? t('panel.activity', { activity: brief.activity }) : t('panel.brief.preparing')}</p>
		{:else if brief.state === 'failed'}
			<p class="activity err">{t('panel.brief.failed')}{brief.activity ? `: ${brief.activity}` : ''}</p>
		{:else if brief.state === 'choose'}
			<p class="activity">{t('panel.brief.choose')}</p>
			<div class="candidates">
				{#each brief.candidates ?? [] as name (name)}
					<button type="button" class="btn" onclick={() => send({ type: 'choose_candidate', name })}>{name}</button>
				{/each}
			</div>
		{:else if brief.activity}
			<p class="activity">{t('panel.activity', { activity: brief.activity })}</p>
		{/if}
		{#if brief.sections.length}
			<div class="sections" {@attach links}>
				{#each brief.sections as section (section.heading)}
					<div class="section" class:folded={folded[section.heading]}>
						<button
							type="button"
							class="heading"
							aria-expanded={!folded[section.heading]}
							onclick={() => (folded[section.heading] = !folded[section.heading])}
						>
							<span class="chev"><Icon name="chevron" size={10} /></span>{section.heading}
						</button>
						{#if !folded[section.heading]}
							<div class="body" {@attach markdown(section.body)}></div>
						{/if}
					</div>
				{/each}
			</div>
		{/if}
	{/if}
</section>

<style>
	.quick {
		margin-left: 6px;
		padding: 0 5px;
		border-radius: 4px;
		font-size: 10px;
		background: var(--accent-soft, var(--surface-2, rgba(127, 127, 127, 0.15)));
	}
	.candidates {
		display: flex;
		flex-direction: column;
		align-items: stretch;
		gap: 4px;
		padding: 0 10px 10px;
	}
	.candidates .btn {
		text-align: left;
		white-space: normal;
		height: auto;
		padding: 4px 8px;
	}
	.brief {
		flex: none;
		margin: 8px 8px 0;
		border-radius: var(--radius-group);
		background: var(--surface);
		box-shadow: inset 0 0 0 0.5px var(--border);
	}
	.head {
		display: flex;
		align-items: center;
	}
	.toggle {
		flex: 1;
		display: flex;
		align-items: center;
		gap: 6px;
		height: 28px;
		padding: 0 12px;
		border: 0;
		background: transparent;
		font-size: 11px;
		font-weight: 650;
		letter-spacing: 0.4px;
		text-transform: uppercase;
		color: var(--muted);
		text-align: left;
	}
	.glyph {
		display: grid;
	}
	.count {
		margin-left: auto;
		min-width: 18px;
		height: 16px;
		padding: 0 5px;
		border-radius: 8px;
		background: var(--surface-2);
		font-size: 10.5px;
		line-height: 16px;
		text-align: center;
		letter-spacing: 0;
	}
	.copy {
		display: grid;
		place-items: center;
		width: 24px;
		height: 24px;
		margin-right: 6px;
		border: 0;
		border-radius: var(--radius);
		background: transparent;
		color: var(--muted);
		opacity: 0;
		transition: opacity 0.12s;
	}
	.brief:hover .copy,
	.copy:focus-visible {
		opacity: 1;
	}
	.copy:hover {
		background: var(--surface-2);
		color: var(--text);
	}
	.title {
		margin: 0;
		padding: 0 12px 6px;
		font-size: 13px;
		font-weight: 600;
	}
	.activity {
		margin: 0;
		padding: 0 12px 10px;
		font-size: 12px;
		color: var(--accent);
	}
	.activity.err {
		color: var(--err);
	}
	.sections {
		padding: 0 6px 8px;
		-webkit-user-select: text;
		user-select: text;
	}
	.section + .section {
		border-top: 1px solid var(--separator);
	}
	.heading {
		display: flex;
		align-items: center;
		gap: 5px;
		width: 100%;
		height: 26px;
		padding: 0 6px;
		border: 0;
		background: transparent;
		font-size: 12px;
		font-weight: 600;
		text-align: left;
		color: var(--text);
	}
	.chev {
		display: grid;
		color: var(--muted);
		transform: rotate(90deg);
		transition: transform 0.12s;
	}
	.folded .chev {
		transform: none;
	}
	.body {
		padding: 0 8px 8px 21px;
		font-size: 12.5px;
		line-height: 1.4;
		overflow-wrap: anywhere;
	}
	.body :global(p),
	.body :global(ul),
	.body :global(ol) {
		margin: 0;
	}
	.body :global(ul),
	.body :global(ol) {
		padding-left: 16px;
	}
	.body :global(li + li) {
		margin-top: 2px;
	}
	.body :global(strong) {
		font-weight: 650;
	}
	.body :global(a) {
		color: var(--accent);
		text-decoration: none;
		border-bottom: 1px solid color-mix(in srgb, var(--accent) 35%, transparent);
		cursor: pointer;
	}
	.spinner {
		width: 9px;
		height: 9px;
		border: 1.5px solid var(--accent);
		border-right-color: transparent;
		border-radius: 50%;
		animation: spin 0.8s linear infinite;
	}
	@keyframes spin {
		to {
			transform: rotate(360deg);
		}
	}
	@media (prefers-reduced-motion: reduce) {
		.spinner {
			animation: none;
		}
		.chev {
			transition: none;
		}
	}
</style>
