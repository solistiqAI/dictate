<script lang="ts">
	// The follow-up ("Nachbereitung"): after the meeting the agent proposes what to record (a note,
	// a task, a mail draft). Nothing is written until the person clicks "Übernehmen" on one; then
	// the app runs that one proposal with only the tool its kind allows.
	import Icon from '../components/Icon.svelte';
	import { send } from '../lib/bridge.svelte.ts';
	import { t } from '../lib/i18n.svelte.ts';
	import type { MeetingProposal } from '../lib/protocol.ts';
	import { links, markdown } from './attach.ts';

	let { proposals }: { proposals: MeetingProposal[] } = $props();

	const isLink = (s: string) => /^https?:\/\//.test(s);
</script>

<section class="proposals" aria-label={t('panel.followup')}>
	<div class="head">
		<span class="label">{t('panel.followup')}</span>
		<span class="hint">{t('panel.followup.hint')}</span>
	</div>
	{#each proposals as p (p.id)}
		<article class="proposal" data-state={p.state}>
			<header>
				<span class="kind">{p.kind}</span>
				<h3>{p.title}</h3>
			</header>
			{#if p.state !== 'dismissed'}
				<div class="body" {@attach links} {@attach markdown(p.body)}></div>
			{/if}
			<div class="actions">
				{#if p.state === 'open'}
					<button type="button" class="btn primary" onclick={() => send({ type: 'apply_proposal', id: p.id })}
						>{t('panel.proposal.apply')}</button
					>
					<button type="button" class="btn" onclick={() => send({ type: 'dismiss_proposal', id: p.id })}
						>{t('panel.proposal.dismiss')}</button
					>
				{:else if p.state === 'applying'}
					<span class="state busy"><i class="spinner" aria-hidden="true"></i>{t('panel.proposal.applying')}</span>
				{:else if p.state === 'done'}
					<span class="state ok"><Icon name="check" size={13} />{t('panel.proposal.done')}</span>
					{#if isLink(p.result)}
						<button type="button" class="link" onclick={() => send({ type: 'open_url', url: p.result })}
							>{t('panel.proposal.open')}</button
						>
					{/if}
				{:else if p.state === 'dismissed'}
					<span class="state">{t('panel.proposal.dismissed')}</span>
					<button type="button" class="link" onclick={() => send({ type: 'apply_proposal', id: p.id })}
						>{t('panel.proposal.apply')}</button
					>
				{:else}
					<span class="state err">{t('panel.proposal.failed')}{p.result ? `: ${p.result}` : ''}</span>
					<button type="button" class="link" onclick={() => send({ type: 'apply_proposal', id: p.id })}
						>{t('panel.proposal.apply')}</button
					>
				{/if}
			</div>
		</article>
	{/each}
</section>

<style>
	.proposals {
		flex: none;
		margin: 8px 8px 0;
	}
	.head {
		display: flex;
		flex-direction: column;
		gap: 1px;
		padding: 4px 4px 6px;
	}
	.label {
		font-size: 11px;
		font-weight: 650;
		letter-spacing: 0.4px;
		text-transform: uppercase;
		color: var(--accent);
	}
	.hint {
		font-size: 11.5px;
		color: var(--muted);
	}
	.proposal {
		padding: 10px 12px;
		border-radius: var(--radius-group);
		background: var(--surface);
		box-shadow: inset 0 0 0 0.5px var(--border);
	}
	.proposal + .proposal {
		margin-top: 6px;
	}
	.proposal[data-state='dismissed'] {
		opacity: 0.55;
		padding-block: 7px;
	}
	.proposal[data-state='done'] {
		box-shadow: inset 0 0 0 0.5px color-mix(in srgb, var(--ok) 50%, transparent);
	}
	header {
		display: flex;
		align-items: baseline;
		gap: 7px;
	}
	.kind {
		flex: none;
		padding: 1px 6px;
		border-radius: 4px;
		background: var(--surface-2);
		font-size: 10.5px;
		font-weight: 600;
		color: var(--muted);
	}
	h3 {
		margin: 0;
		font-size: 13px;
		font-weight: 600;
		line-height: 1.3;
	}
	.body {
		margin-top: 5px;
		font-size: 12.5px;
		line-height: 1.4;
		-webkit-user-select: text;
		user-select: text;
		overflow-wrap: anywhere;
	}
	.body :global(p),
	.body :global(ul) {
		margin: 0;
	}
	.body :global(ul) {
		padding-left: 14px;
	}
	.body :global(p + p),
	.body :global(p + ul) {
		margin-top: 4px;
	}
	.body :global(a) {
		color: var(--accent);
		cursor: pointer;
	}
	.actions {
		display: flex;
		align-items: center;
		gap: 6px;
		margin-top: 8px;
	}
	.proposal[data-state='dismissed'] .actions {
		margin-top: 3px;
	}
	.btn {
		height: 24px;
		padding: 0 12px;
		font-size: 12px;
	}
	.state {
		display: inline-flex;
		align-items: center;
		gap: 5px;
		font-size: 12px;
		color: var(--muted);
	}
	.state.ok {
		color: var(--ok);
		font-weight: 600;
	}
	.state.busy {
		color: var(--accent);
	}
	.state.err {
		color: var(--err);
	}
	.link {
		padding: 0;
		border: 0;
		background: transparent;
		font-size: 12px;
		color: var(--accent);
		cursor: pointer;
	}
	.link:hover {
		text-decoration: underline;
	}
	.spinner {
		width: 9px;
		height: 9px;
		border: 1.5px solid currentColor;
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
	}
</style>
