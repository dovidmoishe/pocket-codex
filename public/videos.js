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
let activeProject = null;
let selectedVersion = null;
let submitting = false;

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
  activeProject = null;
  selectedVersion = null;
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
  updateRenderControls();
  el('render-note').textContent = connected ? '' : 'Connect ChatGPT above before rendering.';
}

function updateRenderControls() {
  const rendering = activePhase === 'rendering';
  el('render-button').disabled = submitting || !connected;
  el('revision-button').disabled = submitting || rendering || !connected;
  el('revision-prompt').readOnly = rendering;
  el('revision-note').textContent = rendering ? 'Making a new version. You can still watch your earlier cuts.'
    : !connected ? 'Connect ChatGPT above to make a new version.' : '';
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
    if (id === activeId && project && (project.phase !== activePhase
      || project.versions?.length !== activeProject?.versions?.length)) showProject(project);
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
    status.textContent = project.synthetic && project.phase === 'transcribing' ? 'Making voiceover' : phaseNames[project.phase];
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
  el('visual-direction').value = project.direction || '';
  const audio = `./api/videos/${project.id}/media?audio=1`;
  el('recording').src = audio;
  el('download-voiceover').href = audio + '&download=1';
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
  const sameProject = activeProject?.id === project.id;
  const newCut = sameProject && project.versions?.length > activeProject.versions?.length;
  if (!sameProject || newCut) selectedVersion = null;
  if (!sameProject) clearMedia();
  activeProject = project;
  activeId = project.id;
  activePhase = project.phase;
  el('new-video').hidden = false;
  el('upload-form').hidden = true;
  el('project-heading').textContent = project.title;
  step(({ review: 'review', render_failed: 'review', rendering: 'video', ready: 'video' })[project.phase] || 'upload');
  el('phase-detail').textContent = ({
    transcribing: project.synthetic ? 'ElevenLabs is making your voiceover and timing its captions.'
      : 'Finding the words and timing in your recording. You can come back to this project later.',
    review: 'Listen back, fix the captions, then approve the script.',
    rendering: 'Making your illustrations and timing them to the recording.',
    ready: 'Watch your video, download it, or ask for changes.',
    render_failed: project.versions?.length ? 'Your earlier versions are still available.' : 'Adjust your notes or try rendering again.',
  })[project.phase] || '';
  el('project-error').textContent = project.error || '';
  const hasCuts = Boolean(project.versions?.length);
  const review = !hasCuts && ['review', 'render_failed'].includes(project.phase);
  el('review-form').hidden = !review;
  if (review) editor(project);
  else if (el('recording').hasAttribute('src')) {
    el('recording').removeAttribute('src');
    el('recording').load();
  }
  el('retry').hidden = project.phase !== 'upload_failed';
  el('retry').textContent = project.synthetic ? 'Retry voiceover' : 'Retry transcription';
  el('result').hidden = !hasCuts;
  if (hasCuts) {
    const cuts = project.versions;
    const picker = el('version-picker');
    picker.replaceChildren(...cuts.map((cut, i) =>
      new Option(`Version ${i + 1}${i === cuts.length - 1 ? ' · Latest' : ''}`, cut.id)
    ));
    selectCut(cuts.some(cut => cut.id === selectedVersion) ? selectedVersion : cuts.at(-1).id);
    el('revision-prompt').value = project.revision?.changes || '';
    if (project.revision) {
      if (!sameProject || project.phase === 'render_failed') selectCut(project.revision.base);
    }
  }
  updateRenderControls();
  for (const button of el('projects').children) {
    button.setAttribute('aria-current', String(button.dataset.projectId === activeId));
  }
}

function selectCut(id) {
  const index = activeProject?.versions?.findIndex(cut => cut.id === id) ?? -1;
  if (index < 0) return;
  selectedVersion = id;
  el('version-picker').value = id;
  const url = `./api/videos/${activeProject.id}/media?version=${id}`;
  if (el('film').getAttribute('src') !== url) el('film').src = url;
  el('download').href = url + '&download=1';
  el('download').download = `creative-desk-v${index + 1}.mp4`;
  const note = activeProject.versions[index].changes;
  el('version-note').hidden = !note;
  el('version-note').textContent = note ? 'Changes in this version: ' + note : '';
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
  activeProject = null;
  selectedVersion = null;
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
  const project = window.location.hash.slice(1);
  if (/^[a-f0-9-]{36}$/i.test(project)) await openProject(project);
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
  if (submitting || !connected) return;
  submitting = true;
  updateRenderControls();
  el('project-error').textContent = '';
  try {
    await request(`videos/${id}/render`, {
      script: el('approved-script').value,
      direction: el('visual-direction').value,
      captions: [...el('captions').querySelectorAll('textarea')].map(caption => caption.value.trim()),
    });
    if (activeId === id) await openProject(id);
  } catch (error) {
    if (activeId === id) el('project-error').textContent = error.message;
  } finally {
    submitting = false;
    updateRenderControls();
  }
});
el('version-picker').addEventListener('change', event => selectCut(event.target.value));
el('revision-form').addEventListener('submit', async event => {
  event.preventDefault();
  if (submitting || !connected || activePhase === 'rendering') return;
  const id = activeId;
  submitting = true;
  updateRenderControls();
  el('project-error').textContent = '';
  try {
    await request(`videos/${id}/revise`, {
      base: selectedVersion,
      changes: el('revision-prompt').value,
    });
    if (activeId === id) await openProject(id);
  } catch (error) {
    if (activeId === id) el('project-error').textContent = error.message;
  } finally {
    submitting = false;
    updateRenderControls();
  }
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
