// The mock's sales call (?mock=sales): a second call with a prospect, a briefing before it, cards
// for the questions and objections that come up, and what the agent proposes to record afterwards.
// Everything here is invented (company, people, numbers, links).

import type { Answer, Step } from './mock-meeting.ts';
import type { MeetingBrief, MeetingProposal } from './protocol.ts';

/** What the preparation reads, one step after the other. */
export const SALES_PREPARING = [
	'Sucht den Termin im Kalender',
	'Liest den Account im CRM',
	'Liest zwei Gesprächsnotizen',
	'Liest das Playbook'
];

export const SALES_BRIEF: MeetingBrief = {
	state: 'ready',
	title: 'Zweites Gespräch · Halvorsen Technik GmbH · 14:00',
	activity: '',
	sections: [
		{
			heading: 'Auf einen Blick',
			body:
				'- Großhandel Industriebedarf, **rund 4.000 Artikel**, zwei Lager\n' +
				'- Stufe: **Discovery** seit 12.11.\n' +
				'- Dabei: **Wiebke Sander** (Leitung Einkauf, kennt uns), **Ole Brandes** (IT, zum ersten Mal)\n' +
				'- ERP: Example ERP, Wechsel für 2027 geplant\n' +
				'- [Account im CRM](https://crm.example.com/accounts/halvorsen)'
		},
		{
			heading: 'Bisherige Gespräche',
			body:
				'- **12.11.** Kennenlernen: größter Schmerz sind die Verschleißteile, zu viel Bestand bei Langsamdrehern, Fehlmengen bei Rennern\n' +
				'- **19.11.** Mail von Frau Sander: bittet um Unterlagen, Datenblatt ging am selben Tag raus\n' +
				'- [Notiz vom 12.11.](https://notes.example.com/halvorsen-12-11)'
		},
		{
			heading: 'Offen & Zusagen',
			body:
				'- **Wir:** ein Beispiel-Ergebnis aus dem Industriebedarf zeigen (zugesagt 12.11.)\n' +
				'- **Halvorsen:** Ansprechpartner IT benennen, heute dabei'
		},
		{
			heading: 'Fragen für heute',
			body:
				'1. Welche Daten kann die IT ohne Anbindung exportieren?\n' +
				'2. Wer entscheidet am Ende mit?\n' +
				'3. Was müsste ein Testlauf zeigen, damit er ein Erfolg ist?'
		},
		{
			heading: 'Wahrscheinliche Einwände',
			body:
				'- **IT-Kapazität, ERP-Wechsel:** für den Start reicht ein Export, keine Anbindung\n' +
				'- **Preis:** erst der Business Case, dann der Preis\n' +
				'- [Playbook](https://notes.example.com/playbook)'
		},
		{
			heading: 'Ihre Sprache',
			body: '„Renner und Penner“, „Verschleißteile“, „Disposition“. Sie sagen nicht „Forecast“.'
		},
		{
			heading: 'Material',
			body: '- [Datenblatt](https://drive.example.com/datenblatt)\n- [Feldliste für den Export](https://drive.example.com/feldliste)'
		}
	]
};

const THEME: Answer = {
	activity: 'Sucht in den Gesprächsnotizen',
	title: 'Verschleißteile: ihr Thema seit dem 12.11.',
	body:
		'Frau Sander am 12.11.: Langsamdreher binden Lager, bei Rennern fehlt Ware.\n' +
		'- Ihr Wort dafür: „Renner und Penner“\n' +
		'- [Notiz vom 12.11.](https://notes.example.com/halvorsen-12-11)',
	highlights: ['Thema: **Verschleißteile**, rund 4.000 Artikel']
};
const IT: Answer = {
	activity: 'Liest das Playbook',
	title: 'Einwand: IT-Kapazität, ERP-Wechsel',
	body:
		'Aus dem Playbook:\n' +
		'- Für den Testlauf reicht ein Export aus dem jetzigen ERP, keine Anbindung\n' +
		'- Feldliste: Artikel, Abverkäufe, Bestände, Lieferzeiten, als CSV\n' +
		'- Einen festen Folgetermin vereinbaren, nicht „nach dem Wechsel“\n' +
		'- [Playbook: Einwände](https://notes.example.com/playbook#einwaende)',
	highlights: ['Thema: **Verschleißteile**, rund 4.000 Artikel', 'IT: **ERP-Wechsel 2027**, Testlauf nur mit Export']
};
const PRICE: Answer = {
	activity: 'Liest das Playbook',
	title: 'Einwand: Preis',
	body:
		'Aus dem Playbook: erst der Wert, dann der Preis.\n' +
		'- Fragen: was kosten Überbestand und Fehlmengen heute?\n' +
		'- Preisfrage so beantworten, wie die [FAQ](https://example.com/faq#preise) es sagt\n' +
		'- Konkrete Zahlen erst mit den Ergebnissen des Testlaufs'
};
const OPEN: Answer = {
	activity: 'Gleicht mit den Fragen für heute ab',
	title: 'Noch nicht gefragt',
	body: '- Wer entscheidet am Ende mit?\n- Was müsste ein Testlauf zeigen, damit er ein Erfolg ist?',
	highlights: [
		'Zusage: **Feldliste** an Ole Brandes',
		'Thema: **Verschleißteile**, rund 4.000 Artikel',
		'IT: **ERP-Wechsel 2027**, Testlauf nur mit Export'
	]
};
const DECIDER: Answer = {
	activity: 'Sucht im CRM',
	title: 'Jan Halvorsen, Geschäftsführer',
	body:
		'Im CRM als Kontakt, noch kein Gespräch mit ihm.\n' +
		'- Frau Sander nannte ihn am 12.11. „den, der am Ende unterschreibt“\n' +
		'- [Kontakt im CRM](https://crm.example.com/contacts/halvorsen-gf)',
	highlights: [
		'Zusage: **Feldliste** an Ole Brandes',
		'Entscheider: **Jan Halvorsen** (GF), noch nicht getroffen',
		'IT: **ERP-Wechsel 2027**, Testlauf nur mit Export',
		'Thema: **Verschleißteile**, rund 4.000 Artikel'
	]
};

export const SALES_SCRIPT: Step[] = [
	{ who: 'others', text: 'Hallo, schön, dass es klappt. Herr Brandes aus unserer IT ist heute auch dabei.' },
	{ who: 'me', text: 'Super, hallo Herr Brandes. Ich würde gern kurz an unser letztes Gespräch anknüpfen.' },
	{ who: 'others', text: 'Gern. Wir haben intern noch mal über die Bestände bei den Verschleißteilen gesprochen, das ist wirklich unser größtes Thema.' },
	{ answer: THEME },
	{ who: 'me', text: 'Ja, die Renner und Penner, das hatten Sie letztes Mal schon erzählt.' },
	{ who: 'others', text: 'Ehrlich gesagt haben wir in der IT gerade keine Kapazität, wir stellen nächstes Jahr das ERP um.' },
	{ answer: IT },
	{ who: 'me', text: 'Verstehe ich gut. Für den Start brauchen wir gar keine Anbindung, ein Export reicht völlig.' },
	{ who: 'others', text: 'Und was würde so etwas am Ende ungefähr kosten?' },
	{ answer: PRICE },
	{ who: 'me', text: 'Das hängt vom Umfang ab. Spannender ist erst mal, was Sie die Überbestände heute kosten.' },
	{ who: 'others', text: 'Okay. Dann schicken Sie uns doch mal die Feldliste, Herr Brandes schaut, was wir exportieren können.' },
	{ answer: OPEN },
	{ who: 'me', text: 'Mache ich gern. Eine Frage noch: Wer wäre bei Ihnen am Ende in der Entscheidung dabei?' },
	{ who: 'others', text: 'Das wäre unsere Geschäftsführung, also Herr Halvorsen selbst.' },
	{ answer: DECIDER }
];

/** The minutes after the call ("Protokoll schreiben" on). */
export const SALES_SUMMARY =
	'## Themen\n' +
	'**Verschleißteile**: Frau Sander bestätigt sie als größtes Thema, „Renner und Penner“.\n\n' +
	'**IT und ERP**: Ole Brandes hat keine Kapazität, das ERP wird 2027 umgestellt; für den Testlauf reicht ein Export.\n\n' +
	'**Preis**: gefragt, auf den Business Case verwiesen.\n' +
	'## Entscheidungen\n- Testlauf nur mit Export, keine Anbindung\n' +
	'## Aufgaben\n- **Wir**: Feldliste an Ole Brandes, bis **Fr, 11.12.**\n- **Ole Brandes**: prüfen, was exportierbar ist\n' +
	'## Offen\n- Termin mit Jan Halvorsen (Geschäftsführer), der am Ende entscheidet';

/** What the agent proposes after the call; each one is written only on "Übernehmen". */
export const SALES_PROPOSALS: MeetingProposal[] = [
	{
		id: 0,
		kind: 'Notiz',
		title: 'Gespräch im CRM festhalten',
		body:
			'Zweites Gespräch mit Wiebke Sander und Ole Brandes (IT).\n' +
			'- Thema Verschleißteile bestätigt\n' +
			'- IT: ERP-Wechsel 2027, Testlauf nur mit Export\n' +
			'- Preis gefragt, auf Business Case verwiesen\n' +
			'- Entscheider: Jan Halvorsen (GF)',
		state: 'open',
		result: ''
	},
	{
		id: 1,
		kind: 'Aufgabe',
		title: 'Feldliste an Ole Brandes schicken',
		body: 'Fällig **Fr, 11.12.** · für dich',
		state: 'open',
		result: ''
	},
	{
		id: 2,
		kind: 'Mail-Entwurf',
		title: 'Danke und Feldliste',
		body:
			'An Wiebke Sander, Ole Brandes · als Antwort auf den Faden vom 19.11.\n\n' +
			'„Vielen Dank für das Gespräch heute. Anbei die Feldliste für den Export …“\n\n' +
			'Anhang: Feldliste. Nur ein Entwurf, nichts wird gesendet.',
		state: 'open',
		result: ''
	},
	{
		id: 3,
		kind: 'Aufgabe',
		title: 'Termin mit Jan Halvorsen vorschlagen',
		body: 'Fällig **Mi, 16.12.** · für dich · Ziel: Testlauf freigeben',
		state: 'open',
		result: ''
	}
];
