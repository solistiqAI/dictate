import { mount } from 'svelte';

import './app.css';
import App from './App.svelte';
import { connect } from './lib/bridge.svelte.ts';
import { watchTheme } from './lib/theme.ts';

watchTheme();

mount(App, { target: document.getElementById('app')! });
void connect();
