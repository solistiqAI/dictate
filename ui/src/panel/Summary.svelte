<script lang="ts">
	// The minutes ("Protokoll") after a meeting, when the setting asks for them: written by one
	// pass over the transcript, saved beside it, here to read and copy.
	import Icon from '../components/Icon.svelte';
	import { send } from '../lib/bridge.svelte.ts';
	import { t } from '../lib/i18n.svelte.ts';
	import { links, markdown } from './attach.ts';

	let { summary, open = $bindable(true) }: { summary: string; open?: boolean } = $props();
</script>

<section class="summary" aria-label={t('panel.summary')}>
	<div class="head">
		<button type="button" class="toggle" aria-expanded={open} onclick={() => (open = !open)}>
			<span class="glyph"><Icon name="book" size={13} /></span>
			{t('panel.summary')}
		</button>
		<button
			type="button"
			class="copy"
			title={t('common.copy')}
			aria-label={t('common.copy')}
			onclick={() => send({ type: 'copy', text: summary })}
		>
			<Icon name="copy" size={13} />
		</button>
	</div>
	{#if open}
		<div class="body" {@attach links} {@attach markdown(summary)}></div>
		<p class="saved">{t('panel.summary.saved')}</p>
	{/if}
</section>

<style>
	.summary {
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
	}
	.copy:hover {
		background: var(--surface-2);
		color: var(--text);
	}
	.body {
		padding: 0 12px 6px;
		font-size: 12.5px;
		line-height: 1.4;
		overflow-wrap: anywhere;
		-webkit-user-select: text;
		user-select: text;
	}
	.body :global(h2) {
		margin: 8px 0 2px;
		font-size: 12px;
		font-weight: 650;
	}
	.body :global(h2:first-child) {
		margin-top: 0;
	}
	.body :global(p),
	.body :global(ul),
	.body :global(ol) {
		margin: 0 0 4px;
	}
	.body :global(ul),
	.body :global(ol) {
		padding-left: 16px;
	}
	.body :global(strong) {
		font-weight: 650;
	}
	.saved {
		margin: 0;
		padding: 0 12px 10px;
		font-size: 11px;
		color: var(--muted);
	}
</style>
