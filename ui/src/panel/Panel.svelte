<script lang="ts">
	// The Souffleur's side panel (index.html?view=panel): its own narrow window next to the call.
	import Icon from '../components/Icon.svelte';
	import Brief from './Brief.svelte';
	import Card from './Card.svelte';
	import Highlights from './Highlights.svelte';
	import Meter from './Meter.svelte';
	import Proposals from './Proposals.svelte';
	import Summary from './Summary.svelte';
	import Toggle from '../components/Toggle.svelte';
	import { setConfig } from '../lib/config.svelte.ts';
	import Transcript from './Transcript.svelte';
	import { app, send } from '../lib/bridge.svelte.ts';
	import { t } from '../lib/i18n.svelte.ts';
	import type { AgentPhase, Meeting } from '../lib/protocol.ts';
	import { clock } from '../lib/now.svelte.ts';
	import { elapsed } from '../lib/time.ts';

	let { meeting }: { meeting: Meeting | null } = $props();

	const now = $derived(clock.now);

	// Cards that come in while the panel is open slide in; the ones there at the start do not.
	const opened = Date.now() / 1000;

	const running = $derived(meeting?.running ?? false);
	const status = $derived(meeting?.status);
	// "Beenden" answers at once: the app needs a moment for the last words and the final key
	// facts, the panel says so from the click on (`stopFor`: the meeting the click was for).
	let stopFor = $state<number | null>(null);
	const ending = $derived(running && (!!status?.ending || (stopFor !== null && stopFor === meeting?.started)));

	function stop() {
		stopFor = meeting?.started ?? null;
		send({ type: 'stop_meeting' });
	}

	function resume() {
		stopFor = null;
		send({ type: 'resume_meeting' });
	}

	// "Mit wem? Worum geht's?": a meeting not in the calendar; the briefing takes it instead.
	// It adds to the calendar meeting and wins; on "Starten" without a briefing a quick one comes
	// first and the live agent has the note at once; with a briefing (made ahead) it is worked in.
	let about = $state('');
	const canPrepare = $derived(!!meeting?.can_prepare);
	const hasBrief = $derived(!!meeting?.brief && meeting.brief.state !== 'failed');

	function start() {
		send({ type: 'start_meeting', note: about.trim() });
		about = '';
	}

	function prepare() {
		send({ type: 'prepare_meeting', about: about.trim() });
		about = '';
	}
	const cards = $derived(meeting ? [...meeting.cards].reverse() : []);
	// Raised: the newest answer, and questions still being looked up above it.
	const lead = $derived(cards.findIndex((c) => !c.pending));
	// The status's activity belongs to the newest card being worked on.
	const working = $derived(cards.findIndex((c) => c.pending));
	const lines = $derived(meeting?.lines ?? []);

	const phases = $derived<Record<AgentPhase, string>>({
		off: t('panel.phase.off'),
		starting: t('panel.phase.starting'),
		listening: t('panel.phase.listening'),
		thinking: t('panel.phase.thinking'),
		problem: t('panel.phase.problem')
	});
	const phase = $derived<AgentPhase>(status?.agent ?? 'off');
	const said = $derived(
		phase === 'problem'
			? status?.problem || phases.problem
			: status?.activity
				? t('panel.activity', { activity: status.activity })
				: ending
					? t('panel.ending')
					: phases[phase]
	);
	// A problem the agent did not report itself (e.g. the microphone) shows under the status.
	const problem = $derived(phase !== 'problem' ? (status?.problem ?? '') : '');
	const systemOff = $derived(!status || status.system_audio === 'off');

	// The profile's name for the Souffleur ("" = the app's own).
	const name = $derived(meeting?.name || 'Souffleur');
	const brief = $derived(meeting?.brief ?? null);
	const proposals = $derived(meeting?.proposals ?? []);
	const summary = $derived(meeting?.summary ?? '');
	// "Protokoll schreiben": the setting, switchable here before, during and after a meeting.
	const config = $derived(app.state?.config ?? null);
	// The briefing is open before the meeting and folds away once the first answer comes in
	// (one click brings it back).
	let showBrief = $state(true);
	let hadCards = false;
	$effect(() => {
		const has = cards.length > 0;
		if (has && !hadCards && running) showBrief = false;
		hadCards = has;
	});

	let showTranscript = $state(true);
	let showHighlights = $state(true);
	const highlights = $derived(meeting?.highlights ?? []);
	let question = $state('');
	// The question's height on its own lines (a hidden copy measures it): the field grows to it
	// while the mouse is over it or it has focus, up to eight lines, and is one line otherwise.
	let full = $state(18);

	// Enter sends the question, Shift+Enter starts a new line.
	function key(event: KeyboardEvent) {
		if (event.key !== 'Enter' || event.shiftKey || event.isComposing) return;
		event.preventDefault();
		(event.currentTarget as HTMLTextAreaElement).form?.requestSubmit();
	}

	// Back to one line: from the question's start, as a one-line field shows it.
	function rest(event: TransitionEvent) {
		const field = event.currentTarget as HTMLTextAreaElement;
		if (document.activeElement !== field && field.clientHeight < 30) field.scrollTop = 0;
	}

	function submit(event: SubmitEvent) {
		event.preventDefault();
		const text = question.trim();
		if (!text || !running) return;
		send({ type: 'ask_meeting', text });
		question = '';
	}
</script>

<div class="panel">
	<header>
		<div class="top">
			<div class="title" data-drag>
				<!-- The window keeps macOS's buttons top left; in a browser (mock) stand-ins. -->
				{#if !window.ipc}<span class="lights" aria-hidden="true"><i></i><i></i><i></i></span>{/if}
				<span class="name" data-drag>{name}</span>
				{#if running && meeting?.started}
					<span class="elapsed" data-drag>{elapsed(now - meeting.started)}</span>
				{:else if meeting?.started}
					<span class="elapsed" data-drag>{t('panel.ended')}</span>
				{/if}
			</div>
			{#if ending}
				<button type="button" class="btn stop" disabled aria-busy="true">
					<i class="spinner" aria-hidden="true"></i>{t('panel.ending')}
				</button>
			{:else if running}
				<button type="button" class="btn stop" onclick={stop}>
					<i class="square"></i>{t('common.stop')}
				</button>
			{:else if meeting?.resumable}
				<button type="button" class="btn primary" title={t('panel.resume.title')} onclick={resume}
					>{t('panel.resume')}</button
				>
				<button
					type="button"
					class="btn"
					title={t('panel.new.title')}
					onclick={start}>{t('panel.new')}</button
				>
			{:else if cards.length}
				<button type="button" class="btn primary" onclick={start}>{t('panel.start')}</button>
			{/if}
			<button
				type="button"
				class="icon"
				title={t('common.settings')}
				aria-label={t('common.settings')}
				onclick={() => send({ type: 'open_page', page: 'meeting' })}><Icon name="gear" size={15} /></button
			>
		</div>
		{#if running}
			<div class="status" data-drag>
				<span class="agent" data-phase={phase} data-drag>
					<i class="dot"></i><span class="said" data-drag>{said}</span>
				</span>
				{#if !ending}
					<Meter label={t('panel.me')} who="me" db={status?.mic_db ?? null} />
					<Meter label={t('panel.others')} who="others" db={status?.system_db ?? null} off={systemOff} />
				{/if}
			</div>
			{#if status?.system_audio === 'silent'}
				<p class="hint warn" title={t('panel.silent.title')}>
					{t('panel.silent')} <span class="muted">{t('panel.silent.where')}</span>
				</p>
			{:else if status?.system_audio === 'problem'}
				<p class="hint err">{t('panel.system_problem')}</p>
			{/if}
			{#if problem}<p class="hint err">{problem}</p>{/if}
		{/if}
		{#if config}
			<label class="minutes" title={t('panel.summary.switch.title')}>
				<span>{t('panel.summary.switch')}</span>
				<Toggle
					label={t('panel.summary.switch')}
					checked={config.meeting_summary}
					onchange={(v) => config && setConfig(config, { meeting_summary: v })}
				/>
			</label>
		{/if}
		{#if !running && canPrepare}
			<!-- Before every start, also after a meeting ("Neu"): Enter starts. -->
			<form
				class="about-row"
				onsubmit={(e) => {
					e.preventDefault();
					start();
				}}
			>
				<input
					class="field about"
					type="text"
					aria-label={t('panel.about')}
					title={t('panel.about.title')}
					placeholder={t('panel.about')}
					bind:value={about}
				/>
			</form>
		{/if}
	</header>

	<!-- Between header and question field; scrolls as a whole only when the window is too short. -->
	<div class="body">
		{#if brief}
			<Brief {brief} bind:open={showBrief} />
		{/if}
		{#if !running && summary}
			<Summary {summary} />
		{/if}
		{#if !running && proposals.length}
			<Proposals {proposals} />
		{/if}
		{#if highlights.length}
			<Highlights items={highlights} bind:open={showHighlights} />
		{/if}

		<div class="cards">
			{#each cards as card, i (card.id)}
				<Card
					{card}
					{now}
					newest={lead === -1 || i <= lead}
					fresh={card.at > opened}
					activity={i === working ? (status?.activity ?? '') : ''}
				/>
			{:else}
				<div class="empty">
					{#if running && ending}
						<p>{t('panel.ending')}</p>
					{:else if running}
						<div class="ear" aria-hidden="true"><i></i><i></i><i></i></div>
						<p>{t('panel.listening')}</p>
						<p class="muted">{t('panel.ask_below')}</p>
					{:else}
						<p>{t('panel.idle')}</p>
						<p class="muted">{t('panel.idle.hint')}</p>
						{#if meeting?.resumable}
							<button type="button" class="btn primary big" title={t('panel.resume.title')} onclick={resume}
								>{t('panel.resume')}</button
							>
						{:else}
							<button type="button" class="btn primary big" onclick={start}>{t('panel.start')}</button>
							{#if canPrepare && !hasBrief}
								<p class="muted or">{t('panel.idle.prepare')}</p>
								<button type="button" class="btn" title={t('panel.prepare.title')} onclick={prepare}
									>{t('panel.prepare')}</button
								>
							{:else if canPrepare && about.trim()}
								<button type="button" class="btn note" title={t('panel.note.add.title')} onclick={prepare}
									>{t('panel.note.add')}</button
								>
							{/if}
						{/if}
					{/if}
				</div>
			{/each}
		</div>

		{#if running || lines.length}
			<Transcript {lines} bind:open={showTranscript} />
		{/if}
	</div>

	<form class="ask" onsubmit={submit}>
		<!-- Anchored at the bottom: the field grows upward over the content, the bar keeps its height. -->
		<div class="box" class:tall={full > 18} class:off={!running}>
			<div class="mirror" aria-hidden="true" bind:offsetHeight={full}>{question + ' '}</div>
			<textarea
				class="question"
				rows="1"
				style:--full="{full}px"
				placeholder={running ? t('panel.ask.placeholder') : t('panel.ask.off')}
				aria-label={t('panel.ask')}
				disabled={!running}
				bind:value={question}
				onkeydown={key}
				ontransitionend={rest}
			></textarea>
			<button
				type="submit"
				class="send"
				title={t('panel.ask.send')}
				aria-label={t('panel.ask.send')}
				disabled={!running || !question.trim()}
			>
				<Icon name="send" size={14} />
			</button>
		</div>
	</form>
</div>

<style>
	.minutes {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 8px;
		padding: 4px 14px 8px;
		font-size: 12px;
		color: var(--muted);
	}
	/* Header and question field stay put; only what is between them scrolls. */
	.panel {
		display: flex;
		flex-direction: column;
		height: 100%;
		overflow: hidden;
		background: var(--bg);
	}
	header {
		flex: none;
		padding: 0 12px 8px;
		border-bottom: 1px solid var(--separator);
	}
	/* Level with macOS's window buttons (centred 15 px from the top, 68 px wide with margin);
	   the buttons stay 22 px tall so they keep air to the window's top edge. */
	.top {
		display: flex;
		align-items: center;
		gap: 6px;
		height: 30px;
		padding-left: 66px;
		position: relative;
	}
	.lights {
		position: absolute;
		left: 8px;
		top: 9px;
		display: flex;
		gap: 8px;
	}
	.lights i {
		width: 12px;
		height: 12px;
		border-radius: 50%;
		background: #ff5f57;
	}
	.lights i:nth-child(2) {
		background: #febc2e;
	}
	.lights i:nth-child(3) {
		background: #28c840;
	}
	.title {
		flex: 1;
		min-width: 0;
		align-self: stretch;
		display: flex;
		align-items: center;
		gap: 8px;
		padding-left: 2px;
	}
	.name {
		flex: none;
		font-size: 15px;
		font-weight: 650;
		letter-spacing: -0.3px;
	}
	.elapsed {
		min-width: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		font-size: 12px;
		color: var(--muted);
		font-variant-numeric: tabular-nums;
	}
	.btn {
		height: 22px;
		padding: 0 10px;
		font-size: 12px;
	}
	.stop {
		display: inline-flex;
		align-items: center;
		gap: 6px;
	}
	.square {
		width: 8px;
		height: 8px;
		border-radius: 2px;
		background: var(--err);
	}
	.stop:disabled {
		opacity: 1;
		color: var(--muted);
		cursor: default;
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
	.icon {
		display: grid;
		place-items: center;
		width: 24px;
		height: 24px;
		border: 0;
		border-radius: var(--radius);
		background: transparent;
		color: var(--muted);
	}
	.icon:hover {
		background: var(--surface-2);
		color: var(--text);
	}
	.status {
		display: flex;
		align-items: center;
		gap: 12px;
		height: 20px;
	}
	.agent {
		flex: 1;
		min-width: 0;
		display: flex;
		align-items: center;
		gap: 7px;
		font-size: 12px;
	}
	.said {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.dot {
		flex: none;
		width: 7px;
		height: 7px;
		border-radius: 50%;
		background: var(--muted);
	}
	[data-phase='listening'] .dot {
		background: var(--ok);
		animation: pulse 2.4s ease-in-out infinite;
	}
	[data-phase='thinking'] .dot,
	[data-phase='starting'] .dot {
		background: var(--accent);
		animation: pulse 0.9s ease-in-out infinite;
	}
	[data-phase='thinking'] .said {
		color: var(--accent);
		font-weight: 500;
	}
	[data-phase='problem'] .dot {
		background: var(--err);
	}
	[data-phase='problem'] .said {
		color: var(--err);
	}
	@keyframes pulse {
		50% {
			opacity: 0.3;
			transform: scale(0.75);
		}
	}
	.hint {
		margin: 6px 0 0;
		font-size: 11.5px;
		line-height: 1.35;
	}
	.warn {
		color: var(--warn);
	}
	.err {
		color: var(--err);
	}
	.body {
		flex: 1;
		min-height: 0;
		display: flex;
		flex-direction: column;
		overflow-y: auto;
		overscroll-behavior: contain;
	}
	/* The cards take what is left and scroll on their own; with long key facts in a short window
	   they keep room for an answer and the body scrolls instead. */
	.cards {
		flex: 1 0 0;
		min-height: 150px;
		overflow-y: auto;
		padding-top: 8px;
	}
	.empty {
		display: flex;
		flex-direction: column;
		align-items: center;
		justify-content: center;
		min-height: 100%;
		padding: 24px 32px 40px;
		text-align: center;
		font-size: 12.5px;
	}
	.empty p {
		margin: 0;
		max-width: 270px;
	}
	.empty p + p {
		margin-top: 6px;
		font-size: 12px;
	}
	.empty .or {
		margin-top: 14px;
		margin-bottom: 6px;
	}
	.about-row {
		display: flex;
		padding: 6px 0 2px;
	}
	.about {
		flex: 1;
		min-width: 0;
	}
	.note {
		margin-top: 8px;
	}
	.big {
		margin-top: 16px;
		height: 30px;
		padding: 0 22px;
		font-size: 13px;
	}
	/* Three bars breathing: listening, nothing to say yet. */
	.ear {
		display: flex;
		align-items: center;
		gap: 3px;
		height: 22px;
		margin-bottom: 12px;
	}
	.ear i {
		width: 3px;
		height: 100%;
		border-radius: 2px;
		background: color-mix(in srgb, var(--accent) 55%, transparent);
		animation: breathe 1.8s ease-in-out infinite;
	}
	.ear i:nth-child(2) {
		animation-delay: 0.3s;
	}
	.ear i:nth-child(3) {
		animation-delay: 0.6s;
	}
	@keyframes breathe {
		0%,
		100% {
			transform: scaleY(0.35);
		}
		50% {
			transform: scaleY(1);
		}
	}
	.ask {
		flex: none;
		position: relative;
		z-index: 1;
		height: 51px;
		border-top: 1px solid var(--separator);
	}
	.box {
		position: absolute;
		left: 10px;
		right: 10px;
		bottom: 10px;
	}
	/* The frame draws the field; the text inside is one line (18 px) at rest and grows to its
	   lines while hovered or focused, eight at most, then scrolls. */
	.box {
		padding: 6px 36px 6px 10px;
		border: 1px solid var(--border);
		border-radius: 8px;
		background: var(--surface);
		transition: box-shadow 0.14s;
	}
	.box:focus-within {
		border-color: var(--accent);
		box-shadow: 0 0 0 3px var(--accent-soft);
	}
	.tall:not(.off):hover {
		box-shadow: 0 6px 22px rgb(0 0 0 / 0.18);
	}
	.tall:focus-within {
		box-shadow:
			0 0 0 3px var(--accent-soft),
			0 6px 22px rgb(0 0 0 / 0.18);
	}
	.off {
		opacity: 0.6;
	}
	.question,
	.mirror {
		padding: 0;
		border: 0;
		font-size: 13px;
		line-height: 18px;
		white-space: pre-wrap;
		overflow-wrap: break-word;
	}
	.question {
		display: block;
		width: 100%;
		height: 18px;
		margin: 0;
		resize: none;
		overflow-y: hidden;
		background: transparent;
		outline: none;
		transition: height 0.14s ease;
	}
	.mirror {
		position: absolute;
		left: 10px;
		right: 36px;
		bottom: 6px;
		visibility: hidden;
		pointer-events: none;
	}
	/* A short pause before growing, so the mouse passing by does not make it jump. */
	.box:hover .question:not(:disabled),
	.question:focus {
		height: clamp(18px, var(--full), 144px);
		overflow-y: auto;
		transition: height 0.14s ease 0.1s;
	}
	.question:focus {
		transition-delay: 0s;
	}
	.send {
		position: absolute;
		right: 4px;
		bottom: 4px;
		display: grid;
		place-items: center;
		width: 22px;
		height: 22px;
		border: 0;
		border-radius: 6px;
		background: var(--accent);
		color: var(--accent-text);
	}
	.send:disabled {
		background: var(--surface-2);
		color: var(--muted);
	}
	@media (prefers-reduced-motion: reduce) {
		.dot,
		.ear i,
		.spinner {
			animation: none !important;
		}
		.question {
			transition: none !important;
		}
	}
</style>
