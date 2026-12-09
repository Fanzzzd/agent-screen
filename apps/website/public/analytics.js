// Cookie-free page analytics for agentscreen.app, sent to EU-hosted PostHog through the Worker's /ingest proxy.
// No cookies, no local storage, no session recordings. Do Not Track and Global Privacy Control turn PostHog off.
// Cloudflare Web Analytics runs separately on agentscreen.app without cookies (not EU-only, does not check DNT/GPC).
// Local previews (localhost, *.workers.dev) send nothing unless the URL has ?ph_debug=1.
// The Agent Screen app itself collects no telemetry; this file runs only on the website.
(function () {
  'use strict';
  var nav = window.navigator || {};
  if (nav.doNotTrack === '1' || window.doNotTrack === '1' || nav.globalPrivacyControl === true) return;

  var debug = new URLSearchParams(location.search).get('ph_debug') === '1';
  var host = location.hostname;
  var preview = host === 'localhost' || host === '127.0.0.1' || host === '::1' || host === '[::1]' || /\.workers\.dev$/.test(host);
  if (preview && !debug) return;

  // PostHog's async stub: calls made before array.js arrives queue up and replay once it loads.
  var ph = window.posthog || [];
  if (ph.__SV) return;
  window.posthog = ph;
  ph._i = [];
  ph.init = function (token, config, name) {
    var target = ph;
    if (name !== undefined) target = ph[name] = [];
    else name = 'posthog';
    'init capture register register_once unregister opt_in_capturing opt_out_capturing has_opted_out_capturing set_config reset get_distinct_id'
      .split(' ')
      .forEach(function (method) {
        target[method] = function () {
          target.push([method].concat(Array.prototype.slice.call(arguments)));
        };
      });
    var s = document.createElement('script');
    s.async = true;
    s.src = config.api_host + '/static/array.js';
    document.head.appendChild(s);
    ph._i.push([token, config, name]);
  };
  ph.__SV = 1;

  ph.init('phc_sHNrhBMF2srQ4KLHGpU3DnvWQPpjhmXnsntwXMxzBuRo', {
    api_host: '/ingest',
    ui_host: 'https://eu.posthog.com',
    cookieless_mode: 'always',
    person_profiles: 'never',
    capture_pageview: true,
    capture_pageleave: true,
    autocapture: true,
    disable_session_recording: true,
    debug: debug,
  });

  var page = location.pathname;
  var GUIDES = ['/claude-code/', '/codex/', '/mcp-clients/', '/phone-screens/', '/autonomy/', '/virtual-display/'];

  function capture(event, props) {
    props.page = page;
    window.posthog.capture(event, props);
  }

  // Where on the page a link sits: header, hero, install, cta, footer, or inline.
  function placement(el) {
    if (el.closest('footer')) return 'footer';
    if (el.closest('header.top')) return 'header';
    if (el.closest('.end, .doc-cta')) return 'cta';
    if (el.closest('.hero, .doc-hero')) return 'hero';
    if (el.closest('#install, .install, #setup')) return 'install';
    return 'inline';
  }

  // The named part of the page a link sits in, for guide traffic.
  function section(el) {
    if (el.closest('footer')) return 'footer';
    if (el.closest('header.top')) return 'header';
    if (el.closest('.breadcrumb')) return 'breadcrumb';
    if (el.closest('.doc-toc')) return 'toc';
    if (el.closest('.end, .doc-cta')) return 'cta';
    if (el.closest('.related-guides')) return 'related_guides';
    var box = el.closest('section, .hero, .doc-hero');
    if (!box) return 'inline';
    return box.id || (box.classList && box.classList[0]) || 'inline';
  }

  function commandKind(text) {
    if (/\bbrew tap\b/.test(text)) return 'homebrew';
    if (/\bmcp (install|add)\b/.test(text)) return 'mcp_install';
    if (/\bnpx skills\b/.test(text)) return 'skills';
    if (/\bclaude plugin\b/.test(text)) return 'plugin';
    return 'client_config';
  }

  // Capture phase, so a handler that stops propagation (the Peek "Try" button does) still counts.
  document.addEventListener(
    'click',
    function (e) {
      var target = e.target instanceof Element ? e.target : null;
      if (!target) return;

      if (target.closest('.copy')) return;

      var a = target.closest('a[href]');
      if (!a) return;
      var url;
      try {
        url = new URL(a.getAttribute('href'), location.href);
      } catch (_) {
        return;
      }

      // A link to one release's notes, such as the hero's "v0.1.50 notes".
      var tag = url.hostname === 'github.com' && /^\/Fanzzzd\/agent-screen\/releases\/tag\/v?([^/?#]+)/i.exec(url.pathname);
      if (tag) {
        capture('release_notes_clicked', { version: tag[1] });
        return;
      }
      // A DMG download is /download, a .dmg file, a .dmg button, or a link that says it downloads the DMG.
      // A plain "Releases" or "GitHub Releases" link to the same page counts as a GitHub click.
      var directDownload = url.origin === location.origin && /^\/download\/?$/i.test(url.pathname);
      var latest = url.hostname === 'github.com' && /^\/Fanzzzd\/agent-screen\/releases\/latest\/?$/i.test(url.pathname);
      if (directDownload || /\.dmg$/i.test(url.pathname) || (latest && (a.classList.contains('dmg') || /\bdownload\b/i.test(a.textContent)))) {
        capture('download_dmg_clicked', { placement: placement(a) });
        return;
      }
      if (url.hostname === 'github.com') {
        capture('github_clicked', { placement: placement(a), href: url.origin + url.pathname });
        return;
      }
      // Same-page links (the table of contents, #faq) are not guide traffic.
      if (url.origin === location.origin && url.pathname !== location.pathname) {
        var path = url.pathname.endsWith('/') ? url.pathname : url.pathname + '/';
        if (GUIDES.indexOf(path) !== -1) capture('guide_clicked', { target_path: path, source_section: section(a) });
      }
    },
    true
  );

  // The page's copy buttons send as:copied only after the clipboard took the command,
  // so a refused clipboard write is never counted.
  document.addEventListener('as:copied', function (e) {
    var copy = e.target instanceof Element ? e.target.closest('.copy') : null;
    if (!copy) return;
    var bar = copy.closest('.code-bar');
    var label = bar && bar.querySelector('span');
    capture('install_command_copied', {
      command_kind: copy.getAttribute('data-copy-kind') || commandKind(copy.getAttribute('data-copy') || ''),
      label: copy.getAttribute('data-copy-label') || (label ? label.textContent.trim() : ''),
    });
  });

  // Peek on the home page: count each time it opens, and what opened it.
  var wrap = document.querySelector('.peek-wrap');
  if (wrap && window.MutationObserver) {
    var trigger = 'hover';
    wrap.addEventListener('pointerenter', function (e) {
      if (e.pointerType === 'mouse') trigger = 'hover';
    });
    wrap.addEventListener('focusin', function () {
      if (trigger !== 'icon_click' && trigger !== 'try_button') trigger = 'focus';
    });
    document.addEventListener(
      'click',
      function (e) {
        var t = e.target instanceof Element ? e.target : null;
        if (!t) return;
        if (t.closest('.try')) trigger = 'try_button';
        else if (t.closest('.peek-btn')) trigger = 'icon_click';
      },
      true
    );
    var open = wrap.classList.contains('open');
    new MutationObserver(function () {
      var now = wrap.classList.contains('open');
      if (now && !open) capture('peek_opened', { trigger: trigger });
      open = now;
      if (!now) trigger = 'hover';
    }).observe(wrap, { attributes: true, attributeFilter: ['class'] });
  }

  // toggle doesn't bubble; listen in the capture phase.
  document.addEventListener(
    'toggle',
    function (e) {
      var d = e.target;
      if (!(d instanceof HTMLDetailsElement) || !d.classList.contains('faq-item') || !d.open) return;
      var summary = d.querySelector('summary');
      capture('faq_toggled', { question: summary ? summary.textContent.trim() : '' });
    },
    true
  );
})();
