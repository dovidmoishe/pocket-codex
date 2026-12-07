'use strict';

const el = id => document.getElementById(id);
const phaseNames = {
  transcribing: 'Transcribing', review: 'Review script', rendering: 'Making video',
  ready: 'Ready to preview', upload_failed: 'Transcription failed', render_failed: 'Render failed',
};
let activeId = null;
let activePhase = null;
let connected = false;
let unlocked = false;
let refreshing = false;
let hasProjects = false;
let scriptFollowsCaptions = false;

async function request(path, body) {
  const headers = {};
  if (body !== undefined) headers['X-Pocket-Request'] = '1';
  if (body !== undefined && !(body instanceof FormData)) {
    headers['Content-Type'] = 'application/json';
    body = JSON.stringify(body);
  }
  const res = await fetch('./api/' + path, { method: body === undefined ? 'GET' : 'POST', headers, body });
  const value = await res.json().catch(() => ({}));
  if (!res.ok) {
    if (res.status === 401 && path !== 'login') showAccess();
    throw new Error(value.error || `Request failed (${res.status}). Try again.`);
  }
  return value;
}

function showAccess() {
  unlocked = false;
  connected = false;
  el('studio').hidden = true;
  el('startup').hidden = true;
  el('lock').hidden = true;
  el('access').hidden = false;
  el('device-code').textContent = '';
  el('open-auth').removeAttribute('href');
  clearMedia();
  activeId = null;
  activePhase = null;
}

function clearMedia() {
  for (const id of ['recording', 'film']) {
    const media = el(id);
    if (media.hasAttribute('src')) {
      media.removeAttribute('src');
      media.load();
    }
  }
}

function account(info) {
  connected = info.status === 'connected';
  el('connection').dataset.connected = connected;
  el('account-heading').textContent = connected ? 'ChatGPT connected' : 'Connect ChatGPT to get started';
  onboardingLayout();
  el('account-help').hidden = connected || info.status === 'pending';
  el('device-help').hidden = info.status !== 'pending';
  el('connect').hidden = !['disconnected', 'failed'].includes(info.status);
  el('connect').textContent = info.status === 'failed' ? 'Try sign-in again' : 'Connect ChatGPT';
  el('device').hidden = !info.challenge;
  el('open-auth').hidden = !info.challenge;
  if (info.challenge) {
    el('device-code').textContent = info.challenge.code;
    el('open-auth').href = info.challenge.url;
  } else {
    el('device-code').textContent = '';
    el('open-auth').removeAttribute('href');
  }
  const messages = {
    disconnected: 'After this one-time setup, you can upload your voiceover.',
    pending: info.challenge ? 'Waiting for you to finish signing in.' : 'Preparing your sign-in link…',
    in_progress: 'Sign-in is open in another browser session.',
    failed: 'Sign-in did not finish. Enable device code login in ChatGPT Security and try again.',
    connected: '',
  };
  el('account-state').textContent = messages[info.status] || '';
  el('render-button').disabled = !connected;
  el('render-note').textContent = connected ? '' : 'Connect ChatGPT above before rendering.';
}

async function refresh() {
  if (!unlocked || refreshing) return;
  refreshing = true;
  const id = activeId;
  try {
    const [info, projects, project] = await Promise.all([
      request('video/account'), request('videos'), id && request('videos/' + id),
    ]);
    if (!unlocked) return;
    projectsList(projects);
    account(info);
    if (id === activeId && project && project.phase !== activePhase) showProject(project);
  } catch (error) {
    if (unlocked) el('project-error').textContent = error.message;
  } finally {
    refreshing = false;
  }
}

function onboardingLayout() {
  el('studio-layout').hidden = !connected && !hasProjects;
}

function projectsList(projects) {
  hasProjects = projects.length > 0;
  el('project-list').hidden = !hasProjects;
  el('studio-layout').classList.toggle('has-projects', hasProjects);
  const selected = document.activeElement?.dataset.projectId;
  el('projects').replaceChildren(...projects.map(project => {
    const button = document.createElement('button');
    button.type = 'button';
    button.dataset.projectId = project.id;
    button.setAttribute('aria-current', String(project.id === activeId));
    button.textContent = project.title;
    const status = document.createElement('span');
    status.textContent = phaseNames[project.phase];
    button.append(status);
    button.addEventListener('click', () => openProject(project.id));
    return button;
  }));
  if (selected) {
    [...el('projects').children].find(button => button.dataset.projectId === selected)?.focus();
  }
}

function editor(project) {
  scriptFollowsCaptions = !project.script;
  el('approved-script').value = project.script || project.cues.map(cue => cue.text).join(' ');
  el('recording').src = `./api/videos/${project.id}/media?audio=1`;
  el('captions').replaceChildren(...project.cues.map((cue, i) => {
    const group = document.createElement('div');
    group.className = 'timed-caption';
    const label = document.createElement('label');
    const whole = Math.floor(cue.start);
    label.textContent = `${Math.floor(whole / 60)}:${String(whole % 60).padStart(2, '0')}`;
    label.htmlFor = `caption-${i}`;
    const caption = document.createElement('textarea');
    caption.id = label.htmlFor;
    caption.rows = 2;
    caption.maxLength = 160;
    caption.required = true;
    caption.value = cue.text;
    group.append(label, caption);
    return group;
  }));
}

function step(current) {
  for (const name of ['upload', 'review', 'video']) {
    if (name === current) el('step-' + name).setAttribute('aria-current', 'step');
    else el('step-' + name).removeAttribute('aria-current');
  }
}

function showProject(project) {
  activeId = project.id;
  activePhase = project.phase;
  el('new-video').hidden = false;
  clearMedia();
  el('upload-form').hidden = true;
  el('project-heading').textContent = project.title;
  step(({ review: 'review', render_failed: 'review', rendering: 'video', ready: 'video' })[project.phase] || 'upload');
  el('phase-detail').textContent = ({
    transcribing: 'Finding the words and timing in your recording. You can come back to this project later.',
    review: 'Listen back, fix the captions, then approve the script.',
    rendering: 'Making your illustrations and timing them to the recording.',
    ready: 'Your video is ready to watch or download.',
  })[project.phase] || '';
  el('project-error').textContent = project.error || '';
  const review = ['review', 'render_failed'].includes(project.phase);
  el('review-form').hidden = !review;
  if (review) editor(project);
  el('retry').hidden = project.phase !== 'upload_failed';
  el('result').hidden = project.phase !== 'ready';
  if (project.phase === 'ready') {
    const url = `./api/videos/${project.id}/media`;
    el('film').src = url;
    el('download').href = url + '?download=1';
    el('download').download = 'creative-desk-video.mp4';
  }
  for (const button of el('projects').children) {
    button.setAttribute('aria-current', String(button.dataset.projectId === activeId));
  }
}

async function openProject(id) {
  activeId = id;
  activePhase = null;
  try {
    const project = await request('videos/' + id);
    if (id === activeId) {
      showProject(project);
      el('project-heading').focus();
    }
  } catch (error) {
    if (id === activeId) el('project-error').textContent = error.message;
  }
}

function newVideo(focus = true) {
  el('new-video').hidden = true;
  activeId = null;
  activePhase = null;
  clearMedia();
  el('upload-form').hidden = false;
  for (const id of ['retry', 'review-form', 'result']) el(id).hidden = true;
  el('project-heading').textContent = 'Upload your voiceover';
  step('upload');
  el('phase-detail').textContent = 'We’ll transcribe your recording so you can check the words.';
  el('project-error').textContent = '';
  for (const button of el('projects').children) button.setAttribute('aria-current', 'false');
  if (focus) el('voiceover').focus();
}

async function start() {
  await request('video/account');
  unlocked = true;
  el('access').hidden = true;
  el('startup').hidden = true;
  el('studio').hidden = false;
  el('lock').hidden = false;
  hasProjects = false;
  onboardingLayout();
  newVideo(false);
  await refresh();
}

el('unlock-form').addEventListener('submit', async event => {
  event.preventDefault();
  const button = event.submitter;
  button.disabled = true;
  el('access-error').textContent = '';
  try {
    await request('login', { key: el('key').value });
    el('key').value = '';
    await start();
  } catch (error) {
    el('access-error').textContent = error.message;
  } finally {
    button.disabled = false;
  }
});
el('lock').addEventListener('click', async () => {
  try { await request('logout', {}); showAccess(); }
  catch (error) { if (unlocked) el('project-error').textContent = error.message; }
});
el('connect').addEventListener('click', async () => {
  el('connect').disabled = true;
  try { account(await request('video/account', {})); }
  catch (error) { el('account-state').textContent = error.message; }
  finally { el('connect').disabled = false; }
});
el('copy-code').addEventListener('click', async () => {
  try {
    await navigator.clipboard.writeText(el('device-code').textContent);
    el('account-state').textContent = 'Code copied. Paste it on the OpenAI sign-in page.';
  } catch {
    el('account-state').textContent = 'Select the code and copy it manually.';
  }
});
el('new-video').addEventListener('click', () => newVideo());
el('upload-form').addEventListener('submit', async event => {
  event.preventDefault();
  const button = event.submitter;
  button.disabled = true;
  el('project-error').textContent = '';
  el('phase-detail').textContent = 'Uploading your recording…';
  try {
    const form = new FormData(event.currentTarget);
    if (!String(form.get('title')).trim()) {
      const filename = el('voiceover').files[0]?.name || '';
      const title = filename.replace(/\.[^.]+$/, '').replace(/[\u0000-\u001f\u007f]/g, '').trim();
      form.set('title', [...title].slice(0, 100).join('') || 'Untitled video');
    }
    const created = await request('videos', form);
    el('upload-form').reset();
    await openProject(created.id);
    await refresh();
  } catch (error) {
    el('phase-detail').textContent = '';
    el('project-error').textContent = error.message;
  } finally { button.disabled = false; }
});
el('approved-script').addEventListener('input', () => { scriptFollowsCaptions = false; });
el('captions').addEventListener('input', () => {
  if (scriptFollowsCaptions) {
    el('approved-script').value = [...el('captions').querySelectorAll('textarea')]
      .map(caption => caption.value.trim()).join(' ');
  }
});
el('review-form').addEventListener('submit', async event => {
  event.preventDefault();
  const id = activeId;
  const button = event.submitter;
  button.disabled = true;
  el('project-error').textContent = '';
  try {
    await request(`videos/${id}/render`, {
      script: el('approved-script').value,
      captions: [...el('captions').querySelectorAll('textarea')].map(caption => caption.value.trim()),
    });
    if (activeId === id) await openProject(id);
  } catch (error) {
    if (activeId === id) el('project-error').textContent = error.message;
  } finally { button.disabled = !connected; }
});
el('retry').addEventListener('click', async event => {
  const id = activeId;
  const button = event.currentTarget;
  button.disabled = true;
  try {
    await request(`videos/${id}/transcribe`, {});
    if (activeId === id) await openProject(id);
  } catch (error) {
    if (activeId === id) el('project-error').textContent = error.message;
  } finally { button.disabled = false; }
});
start().catch(error => {
  if (!el('access').hidden) return;
  el('startup').textContent = error.message;
});
setInterval(refresh, 2500);
