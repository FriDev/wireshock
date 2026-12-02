'use strict';

const $ = id => document.getElementById(id);
const element = (tag, text, className) => {
  const node = document.createElementNS('http://www.w3.org/1999/xhtml', tag);
  if (text !== undefined) node.textContent = text;
  if (className) node.className = className;
  return node;
};
const svg = (tag, attributes) => {
  const node = document.createElementNS('http://www.w3.org/2000/svg', tag);
  for (const [name, value] of Object.entries(attributes)) node.setAttribute(name, value);
  return node;
};
const number = new Intl.NumberFormat();
const date = new Intl.DateTimeFormat(undefined, { dateStyle: 'medium', timeStyle: 'short' });
const dayLabel = new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric', timeZone: 'UTC' });
const dayMs = 86_400_000;

function status(id, message, isError = false) {
  $(id).textContent = message;
  $(id).classList.toggle('error', isError);
}

async function request(path, options = {}) {
  const response = await fetch('/api/admin/' + path, {
    ...options,
    cache: 'no-store',
    credentials: 'same-origin',
    headers: { 'X-WireShock': '1', ...(options.body ? { 'Content-Type': 'application/json' } : {}) },
  });
  if (response.status === 401 || response.status === 403) {
    $('overview').hidden = true;
    for (const id of ['user-list', 'invite-list']) $(id).replaceChildren();
    location.reload();
    throw new Error('Administration access expired.');
  }
  if (!response.ok) throw new Error('The request failed. Please try again.');
  return response.json();
}

function renderChart(data) {
  const first = data.today - 29;
  const byDay = new Map(data.signups.map(({ day, count }) => [day, count]));
  const days = Array.from({ length: 30 }, (_, i) => first + i);
  const counts = days.map(day => byDay.get(day) ?? 0);
  const total = counts.reduce((sum, count) => sum + count, 0);
  const dateAt = day => dayLabel.format(day * dayMs);
  $('signup-range').textContent = dateAt(first) + ' – ' + dateAt(data.today) + ' · UTC';
  $('signup-total').textContent = number.format(total);
  $('signup-week').textContent = number.format(data.totals.new_7d) + ' in the last 7 calendar days';
  $('trend').replaceChildren();
  if (!total) {
    $('trend').append(element('p', 'No signups in this period.', 'chart-empty'));
    return;
  }
  const chart = svg('svg', { viewBox: '0 0 600 112', preserveAspectRatio: 'none', role: 'img',
    'aria-label': 'Daily signups: ' + days.map((day, i) => dateAt(day) + ' ' + counts[i]).join(', ') });
  chart.classList.add('chart');
  for (const y of [1, 55, 110]) chart.append(svg('line', { x1: 0, y1: y, x2: 600, y2: y }));
  const peak = Math.max(...counts);
  counts.forEach((count, i) => {
    if (!count) return;
    const height = 106 * count / peak;
    const bar = svg('rect', { x: i * 20 + 2, y: 110 - height, width: 16, height, rx: 2 });
    const title = svg('title', {});
    title.textContent = dateAt(days[i]) + ': ' + count;
    bar.append(title);
    chart.append(bar);
  });
  const labels = element('div', undefined, 'chart-meta');
  labels.append(element('span', dateAt(first)), element('span', 'Peak: ' + number.format(peak) + ' per day'), element('span', dateAt(data.today)));
  $('trend').append(chart, labels);
}

function renderHealth(health) {
  const job = health.housekeeping;
  let housekeeping = ['Awaiting first run', 'neutral', 'Daily cleanup will report after it runs.'];
  if (job) {
    const last = job.last_success_at ? date.format(job.last_success_at) : 'No successful run recorded';
    const overdue = health.checked_at - job.scheduled_at > 36 * 3_600_000;
    housekeeping = [
      overdue ? 'Overdue' : job.succeeded ? 'Succeeded' : 'Failed',
      overdue ? 'warn' : job.succeeded ? 'good' : 'bad',
      'Last success: ' + last,
    ];
  }
  const configured = (enabled, description) => [enabled ? 'Configured' : 'Not configured', 'neutral', description];
  const watches = health.gmail_watches;
  const rows = [
    ['Admin API', 'Responding', 'good', 'Authenticated request completed.'],
    ['Global database', 'Responding', 'good', 'Account totals query: ' + number.format(health.totals_query_ms) + ' ms.'],
    ['Daily housekeeping', ...housekeeping],
    ['Gmail push watches', number.format(watches.active) + ' active', 'neutral',
      number.format(watches.expiring) + ' expire within 24 hours · ' + number.format(watches.expired) + ' expired'],
    ['Email sign-in', ...configured(health.email_sign_in, 'Sign-in link and code delivery configuration.')],
    ['Google sign-in', ...configured(health.google_sign_in, 'Hosted sign-in provider configuration.')],
    ['Web push', ...configured(health.push, 'Browser notification configuration.')],
  ];
  $('checks').replaceChildren(...rows.map(([label, value, tone, detail]) => {
    const row = element('li');
    const state = element('span', value, 'check-state');
    state.dataset.status = tone;
    row.append(element('strong', label), state, element('p', detail, 'row-meta'));
    return row;
  }));
}

let overviewRequest = 0;
async function loadOverview() {
  const sequence = ++overviewRequest;
  try {
    const data = await request('overview');
    if (sequence !== overviewRequest) return;
    const countLabels = {
      users: 'Registered users', verified: 'Verified emails', active_7d: 'Active users · 7 days',
      active_30d: 'Active users · 30 days', paid: 'Paid users', paid_mailboxes: 'Paid mailbox seats',
      passkey_users: 'Users with passkeys', open_invites: 'Open invites',
    };
    $('metrics').replaceChildren(...Object.entries(countLabels).map(([key, label]) => {
      const cell = element('div');
      cell.append(element('dt', label), element('dd', number.format(data.totals[key])));
      return cell;
    }));
    $('policy').textContent = ({ open: 'Signups open', invite: 'Invite only', closed: 'Signups closed' })[data.signup_policy] ?? data.signup_policy;
    renderChart(data);
    renderHealth(data.health);
    $('updated').textContent = 'Checked ' + date.format(data.health.checked_at);
    $('overview').hidden = false;
    status('notice', '');
  } catch {
    if (sequence !== overviewRequest) return;
    $('overview').hidden = true;
    $('updated').textContent = '';
    status('notice', 'Operations data is unavailable. Use Refresh to check again.', true);
  }
}

function userRow(user) {
  const row = element('div', undefined, 'user-row');
  const name = user.name?.trim();
  const identity = element('div', undefined, 'user-id');
  identity.append(element('strong', name || user.email));
  if (user.is_admin) identity.append(element('span', 'Admin', 'tag'));
  if (name) identity.append(element('p', user.email, 'row-meta'));
  const verification = user.email_verified ? 'Verified' : 'Unverified';
  identity.append(element('p', verification + ' · ' + user.passkeys + (user.passkeys === 1 ? ' passkey' : ' passkeys'), 'row-meta'));
  const joined = element('div');
  joined.append(element('p', 'Joined', 'user-label'), element('p', date.format(user.created_at), 'row-meta'));
  const activity = element('div');
  activity.append(element('p', 'Last seen', 'user-label'), element('p', user.last_seen_at ? date.format(user.last_seen_at) : 'No retained session', 'row-meta'));
  const plan = element('div', undefined, 'user-plan');
  const select = element('select');
  select.setAttribute('aria-label', 'Assigned plan for ' + user.email);
  for (const [key, label] of [['free', 'Free'], ['pro', 'Pro']]) {
    const option = element('option', label);
    option.value = key;
    select.append(option);
  }
  select.value = user.plan;
  select.addEventListener('change', async () => {
    select.disabled = true;
    try {
      const saved = await request('users/' + encodeURIComponent(user.id), { method: 'PATCH', body: JSON.stringify({ plan: select.value }) });
      user.plan = saved.plan;
      status('user-status', 'Plan saved for ' + user.email + '.');
    } catch {
      status('user-status', 'The plan could not be saved. Try again.', true);
    } finally {
      select.value = user.plan;
      select.disabled = false;
    }
  });
  plan.append(select);
  if (user.paid_accounts) plan.append(element('p', number.format(user.paid_accounts) + ' paid seats', 'row-meta'));
  row.append(identity, joined, activity, plan);
  return row;
}

let page = 0;
let search = '';
let directoryRequest = 0;
async function loadUsers(target = page) {
  const sequence = ++directoryRequest;
  $('previous').disabled = $('next').disabled = true;
  status('user-status', 'Loading users…');
  $('user-list').replaceChildren();
  try {
    const data = await request('users?' + new URLSearchParams({ q: search, page: target }));
    if (sequence !== directoryRequest) return;
    page = target;
    $('user-list').replaceChildren(...data.users.map(userRow));
    status('user-status', data.users.length ? '' : 'No users match this search.');
    $('pagination').hidden = !data.more && page === 0;
    $('page-number').textContent = 'Page ' + (page + 1);
    $('previous').disabled = page === 0;
    $('next').disabled = !data.more;
  } catch {
    if (sequence !== directoryRequest) return;
    $('pagination').hidden = true;
    status('user-status', 'Users could not be loaded. Use Refresh or search again.', true);
  }
}

function inviteRow(invite) {
  const row = element('div', undefined, 'invite-row');
  const expired = invite.expires_at != null && invite.expires_at <= Date.now();
  const detail = element('div');
  detail.append(element('strong', invite.email || invite.note || invite.code));
  if (invite.email && invite.note) detail.append(element('p', invite.note, 'row-meta'));
  const state = invite.used_at ? 'Used ' + date.format(invite.used_at) : expired ? 'Expired' :
    invite.expires_at ? 'Expires ' + date.format(invite.expires_at) : 'Never expires';
  detail.append(element('p', state, 'row-meta'));
  const actions = element('div', undefined, 'invite-actions');
  if (!invite.used_at && !expired) {
    const link = element('a', 'Invite link');
    link.href = '/#/signup?invite=' + encodeURIComponent(invite.code);
    const copy = element('button', 'Copy link');
    copy.type = 'button';
    copy.addEventListener('click', async () => {
      try {
        await navigator.clipboard.writeText(link.href);
        status('invite-status', 'Invite link copied.');
      } catch {
        status('invite-status', 'Could not copy automatically. Copy the invite link from its menu.', true);
      }
    });
    const revoke = element('button', 'Revoke');
    revoke.type = 'button';
    revoke.addEventListener('click', async () => {
      if (!confirm('Revoke this signup invite?')) return;
      revoke.disabled = true;
      try {
        await request('invites/' + encodeURIComponent(invite.code), { method: 'DELETE' });
        await Promise.all([loadInvites(), loadOverview()]);
      } catch {
        status('invite-status', 'The invite could not be revoked. Try again.', true);
        revoke.disabled = false;
      }
    });
    actions.append(link, copy, revoke);
  }
  row.append(detail, actions);
  return row;
}

let inviteRequest = 0;
async function loadInvites(message = '') {
  const sequence = ++inviteRequest;
  status('invite-status', 'Loading invites…');
  try {
    const invites = await request('invites');
    if (sequence !== inviteRequest) return;
    $('invite-list').replaceChildren(...invites.map(inviteRow));
    status('invite-status', message || (invites.length ? '' : 'No signup invites yet.'));
  } catch {
    if (sequence !== inviteRequest) return;
    status('invite-status', 'Invites could not be loaded. Use Refresh to try again.', true);
  }
}

$('search-form').addEventListener('submit', event => {
  event.preventDefault();
  search = $('query').value.trim();
  page = 0;
  loadUsers();
});
$('previous').addEventListener('click', () => loadUsers(Math.max(0, page - 1)));
$('next').addEventListener('click', () => loadUsers(page + 1));
$('invite-form').addEventListener('submit', async event => {
  event.preventDefault();
  const submit = event.submitter;
  if (!submit || submit.disabled) return;
  submit.disabled = true;
  try {
    await request('invites', { method: 'POST', body: JSON.stringify({
      email: $('invite-email').value.trim() || null,
      note: $('invite-note').value.trim() || null,
      expires_in_days: Number($('invite-days').value),
    }) });
    event.target.reset();
    await Promise.all([loadInvites('Invite created.'), loadOverview()]);
  } catch {
    status('invite-status', 'The invite could not be created. Check the email and try again.', true);
  } finally {
    submit.disabled = false;
  }
});
const invitesPanel = document.querySelector('.invites');
invitesPanel.addEventListener('toggle', () => {
  if (invitesPanel.open) loadInvites();
});
async function refresh() {
  $('refresh').disabled = true;
  try {
    await Promise.all([loadOverview(), loadUsers(), invitesPanel.open && loadInvites()]);
  } finally {
    $('refresh').disabled = false;
  }
}
$('refresh').addEventListener('click', refresh);
window.addEventListener('pageshow', event => {
  if (event.persisted) location.reload();
});
refresh();
