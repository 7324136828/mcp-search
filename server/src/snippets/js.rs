//! JavaScript run in the page by the snippets.
//!
//! GENERATED verbatim from the Python snippets under server/snippets/<site>/*.py
//! (the embedded r"""...""" blocks). Do not edit by hand; regenerate instead.

/// From bestbuy/check_availability.py, bestbuy/get_reviews.py, bestbuy/product_details.py.
pub(super) const API_JS: &str = r##"async ({path, body, opName}) => {
  try {
    const opts = {method: body ? 'POST' : 'GET', credentials: 'same-origin', headers: {}};
    if (body) {
      opts.headers = {'content-type': 'application/json', 'x-client-id': 'pdp-web', 'x-requested-for-operation-name': opName};
      opts.body = JSON.stringify(body);
    }
    const r = await fetch(path, opts);
    const text = await r.text();
    let json = null;
    try { json = JSON.parse(text); } catch (e) {}
    return {status: r.status, json, text: json ? null : text.slice(0, 400)};
  } catch (e) {
    return {status: 0, json: null, network_error: String(e).slice(0, 300)};
  }
}"##;

/// From bestbuy/check_availability.py, bestbuy/get_reviews.py, bestbuy/product_details.py, bestbuy/search_products.py.
pub(super) const BB_STATE_JS: &str = r##"(readySel) => {
  const title = document.title || '';
  const body = document.body ? (document.body.innerText || '') : '';
  const head = body.slice(0, 3000);
  let state = 'ok';
  if (/access denied/i.test(title) || /you don.t have permission to access/i.test(head)
      || (/reference\s*#\s*\d+\.[0-9a-f]+/i.test(head) && body.length < 3000)) {
    state = 'blocked';
  } else if (/pardon our interruption|verify (that )?you are (a )?human|are you a robot|unusual (traffic|activity)|too many requests|captcha/i
             .test(title + ' ' + head) && body.length < 5000) {
    state = 'blocked';
  } else if (document.querySelector('.country-selection, .country-selection-page, [class*="country-selection"]')
             || (/choose a country/i.test(head) && /united states/i.test(head) && /canada/i.test(head))) {
    state = 'country_splash';
  } else if (/page not found|\b404\b/i.test(title) || /sorry, (we couldn.t find|the page you.re looking for)/i.test(head)) {
    state = 'not_found';
  }
  let ready = false;
  if (state === 'ok') {
    try { ready = readySel ? !!document.querySelector(readySel) : body.trim().length > 0; } catch (e) { ready = false; }
  }
  return {state, ready, title: title.slice(0, 200), url: location.href, text_len: body.length};
}"##;

/// From research/find_documents.py.
pub(super) const COLLECT_JS: &str = r##"() => {
  const out = [];
  const txt = el => (el.innerText || el.textContent || el.getAttribute('title') || el.getAttribute('aria-label') || '').replace(/\s+/g, ' ').trim().slice(0, 200);
  for (const a of document.querySelectorAll('a[href], area[href]')) {
    out.push({url: a.href, text: txt(a), type: (a.getAttribute('type') || '').toLowerCase(),
              download: a.hasAttribute('download'), source: 'link'});
  }
  for (const el of document.querySelectorAll('embed[src], iframe[src], object[data], source[src]')) {
    const raw = el.getAttribute('src') || el.getAttribute('data');
    let u = raw;
    try { u = new URL(raw, document.baseURI).href; } catch (e) {}
    out.push({url: u, text: txt(el), type: (el.getAttribute('type') || '').toLowerCase(),
              download: false, source: el.tagName.toLowerCase()});
  }
  return {items: out, base: document.baseURI};
}"##;

/// From research/extract_page.py.
pub(super) const EXTRACT_JS: &str = r##"([maxChars, maxLinks]) => {
  const norm = s => (s || '').replace(/[ \t\f\v ]+/g, ' ').replace(/\s*\n\s*/g, '\n').replace(/\n{3,}/g, '\n\n').trim();
  const headings = [];
  document.querySelectorAll('h1, h2, h3, h4').forEach(h => {
    const t = (h.innerText || h.textContent || '').replace(/\s+/g, ' ').trim();
    if (t && headings.length < 200) headings.push({level: Number(h.tagName[1]), text: t.slice(0, 200)});
  });
  const links = [];
  const seen = new Set();
  for (const a of document.querySelectorAll('a[href]')) {
    const href = a.href;
    if (!/^https?:/i.test(href) || seen.has(href)) continue;
    seen.add(href);
    links.push({text: (a.innerText || a.textContent || '').replace(/\s+/g, ' ').trim().slice(0, 120), url: href});
    if (links.length >= maxLinks) break;
  }
  const root = document.querySelector('main, article, [role="main"]') || document.body;
  let text = '';
  if (root) {
    const clone = root.cloneNode(true);
    clone.querySelectorAll('script, style, noscript, template, svg, nav, header, footer, aside, iframe, [aria-hidden="true"]').forEach(e => e.remove());
    // innerText of a detached clone ignores layout, so attach it off-screen
    const holder = document.createElement('div');
    holder.style.cssText = 'position:absolute;left:-99999px;top:0;width:1000px;';
    holder.appendChild(clone);
    document.body.appendChild(holder);
    text = norm(clone.innerText || clone.textContent || '');
    holder.remove();
    if (text.length < 200 && root !== document.body) {
      text = norm(document.body.innerText || '');
    }
  }
  const fullLen = text.length;
  const desc = document.querySelector('meta[name="description"], meta[property="og:description"]');
  const lowBody = (document.body ? document.body.innerText : '').slice(0, 3000).toLowerCase();
  return {
    title: document.title || '',
    description: desc ? (desc.getAttribute('content') || '').slice(0, 500) : '',
    lang: document.documentElement.lang || '',
    headings,
    text: text.slice(0, maxChars),
    text_length: fullLen,
    truncated: fullLen > maxChars,
    links,
    has_password: !!document.querySelector('input[type="password"]'),
    challenge: !!document.querySelector('iframe[src*="challenges.cloudflare.com"], #challenge-form, #challenge-stage, .g-recaptcha, iframe[src*="captcha"]') ||
               /verify (that )?you are (a )?human|checking your browser|just a moment\.\.\.|unusual traffic|access denied/.test(lowBody),
    full_text: text.slice(0, 500000),
  };
}"##;

/// From bestbuy/product_details.py.
pub(super) const FIND_SKU_LINK_JS: &str = r##"(sku) => {
  const links = [...document.querySelectorAll('a[href]')].map(a => a.href)
    .filter(h => h.includes('/sku/' + sku) || h.includes('skuId=' + sku) || h.includes('/' + sku + '.p'));
  return links.length ? links[0].split('#')[0] : null;
}"##;

/// From bestbuy/check_availability.py.
pub(super) const PAGE_AVAIL_JS: &str = r##"() => {
  const lines = (document.body ? document.body.innerText : '').split('\n').map(s => s.trim()).filter(Boolean);
  const ai = lines.findIndex(t => /^availability$/i.test(t));
  const hits = [...new Set(lines.filter(t => t.length < 160 && (
      /pickup (at|today|on|in|available|tomorrow)/i.test(t) || /available for pickup/i.test(t) ||
      /nearby store/i.test(t) || /order (now|by) for pickup/i.test(t) || /get it (today|tomorrow|by|on)/i.test(t) ||
      /ready (today|tomorrow|on|in)/i.test(t) || /free shipping|ships (by|in|to)|delivery/i.test(t) ||
      /^(sold out|not available|unavailable|coming soon)\b/i.test(t) || /only \d+ left/i.test(t))))].slice(0, 15);
  return {availability: ai >= 0 ? lines.slice(ai + 1, ai + 14) : [], hits};
}"##;

/// From research/web_search.py.
pub(super) const PARSE_JS: &str = r##"(engine) => {
  const norm = s => (s || '').replace(/\s+/g, ' ').trim();
  // Unwrap engine redirect links to the real destination.
  const unwrap = (href) => {
    try {
      const u = new URL(href, location.href);
      const host = u.hostname;
      if (/duckduckgo\.com$/.test(host) && u.searchParams.get('uddg')) {
        return u.searchParams.get('uddg');
      }
      if (/bing\.com$/.test(host) && u.pathname.startsWith('/ck/')) {
        let v = u.searchParams.get('u') || '';
        if (v.startsWith('a1')) v = v.slice(2);
        if (v) {
          v = v.replace(/-/g, '+').replace(/_/g, '/');
          while (v.length % 4) v += '=';
          const dec = atob(v);
          if (/^https?:\/\//i.test(dec)) return dec;
        }
      }
      return u.href;
    } catch (e) { return href; }
  };
  const out = [];
  const seen = new Set();
  const push = (a, snipEl) => {
    if (!a) return;
    const url = unwrap(a.getAttribute('href') || a.href || '');
    if (!/^https?:\/\//i.test(url) || seen.has(url)) return;
    if (engine === 'duckduckgo' && /duckduckgo\.com\/(y\.js|l\/\?)/.test(url)) return;  // ads
    seen.add(url);
    out.push({
      title: norm(a.innerText || a.textContent).slice(0, 300),
      url,
      snippet: snipEl ? norm(snipEl.innerText || snipEl.textContent).slice(0, 500) : ''
    });
  };
  if (engine === 'bing') {
    document.querySelectorAll('#b_results > li.b_algo, li.b_algo').forEach(li => {
      const a = li.querySelector('h2 a[href]') || li.querySelector('a[href]');
      const cap = li.querySelector('.b_caption p, p.b_lineclamp2, p.b_lineclamp3, p.b_lineclamp4, .b_snippet, p');
      push(a, cap);
    });
  } else {
    document.querySelectorAll('.result, .results_links, .web-result, article[data-testid="result"]').forEach(r => {
      if (r.classList.contains('result--ad') || r.querySelector('.badge--ad')) return;
      const a = r.querySelector('a.result__a[href], h2 a[href], a[data-testid="result-title-a"]');
      const sn = r.querySelector('.result__snippet, [data-result="snippet"], .result-snippet');
      push(a, sn);
    });
  }
  const body = norm(document.body ? document.body.innerText : '').slice(0, 4000).toLowerCase();
  const challenge =
    !!document.querySelector('#b_captcha, .captcha, iframe[src*="captcha"], iframe[src*="challenges.cloudflare.com"], form#challenge-form, .anomaly-modal__modal, #challenge-stage') ||
    /verify (that )?you are (a )?human|unusual traffic|are you a robot|solve the challenge|bots use duckduckgo too|please complete the following challenge|confirm this search was made by a human/.test(body);
  const consent =
    !out.length && (/consent\.|\/consent/.test(location.href) ||
    /before you continue|we value your privacy/.test(body));
  return {results: out, challenge, consent, title: document.title};
}"##;

/// From bestbuy/product_details.py.
pub(super) const PDP_JS: &str = r##"({specKeys, maxSpecs}) => {
  const norm = s => (s || '').replace(/\s+/g, ' ').trim();
  const MONEY = /\$\s?[\d,]+(?:\.\d{2})?/;
  const money = s => { const m = (s || '').match(MONEY); return m ? m[0].replace(/\s/g, '') : null; };
  const body = document.body ? (document.body.innerText || '') : '';
  const lines = body.split('\n').map(s => s.trim()).filter(Boolean);

  // JSON-LD Product block
  let ld = null;
  const walk = node => {
    if (!node || ld) return;
    if (Array.isArray(node)) { node.forEach(walk); return; }
    if (typeof node !== 'object') return;
    const t = node['@type'];
    if (t === 'Product' || (Array.isArray(t) && t.includes('Product'))) { ld = node; return; }
    if (node['@graph']) walk(node['@graph']);
  };
  for (const s of document.querySelectorAll('script[type="application/ld+json"]')) {
    try { walk(JSON.parse(s.textContent)); } catch (e) {}
  }
  let ldOut = null;
  if (ld) {
    let offers = ld.offers || {};
    if (Array.isArray(offers)) offers = offers[0] || {};
    const agg = ld.aggregateRating || {};
    ldOut = {
      name: ld.name || null, sku: ld.sku ? String(ld.sku) : null, model: ld.model || ld.mpn || null,
      gtin: ld.gtin13 || ld.gtin12 || ld.gtin || null,
      brand: (ld.brand && (ld.brand.name || ld.brand)) || null,
      price: offers.price != null ? String(offers.price) : (offers.lowPrice != null ? String(offers.lowPrice) : null),
      currency: offers.priceCurrency || null,
      availability: offers.availability ? String(offers.availability).split('/').pop() : null,
      rating: agg.ratingValue != null ? parseFloat(agg.ratingValue) : null,
      review_count: agg.reviewCount != null ? parseInt(agg.reviewCount, 10) : null,
      description: ld.description ? String(ld.description).slice(0, 1500) : null,
      image: Array.isArray(ld.image) ? ld.image[0] : (ld.image || null),
    };
  }

  // Price block
  const pb = document.querySelector('[data-testid="customer-price"], .priceView-customer-price, [data-testid="price-block"], [class*="price-block"]');
  const pbText = pb ? (pb.innerText || '') : '';
  let price = null;
  const hidden = pbText.match(/(?:current price is|your price for this item is)\s*(\$\s?[\d,]+(?:\.\d{2})?)/i);
  if (hidden) price = hidden[1].replace(/\s/g, '');
  if (!price) {
    let skipNext = false;
    for (const raw of pbText.split('\n')) {
      const line = raw.trim();
      if (!line) continue;
      if (/^(was|comp\.?\s*value|reg(ular)?\.?|save|original|list price)\b/i.test(line)) { if (!MONEY.test(line)) skipNext = true; continue; }
      if (skipNext) { skipNext = false; continue; }
      const m = money(line);
      if (m) { price = m; break; }
    }
  }
  const was = pbText.match(/(?:was|comp\.?\s*value:?|reg(?:ular)?\.?)\s*(\$\s?[\d,]+(?:\.\d{2})?)/i);
  const save = pbText.match(/save\s*(\$\s?[\d,]+(?:\.\d{2})?)/i);

  // SKU / model labels ("SKU:" and "Model:" may sit on their own line)
  const skuM = location.href.match(/\/sku\/(\d{5,9})/) || location.href.match(/[?&]skuId=(\d{5,9})/) || body.match(/SKU:\s*\n?\s*(\d{5,9})/);
  const modelM = body.match(/Model:\s*\n?\s*([A-Za-z0-9][A-Za-z0-9.\-\/_]{1,40})/);
  const codeM = location.href.match(/\/product\/[^/]+\/([A-Z0-9]{6,14})(?:\/|$|\?)/);
  const rt = body.match(/Rating\s+([\d.]+)\s+out of 5 stars?\s+with\s+([\d,]+)\s+reviews?/i);

  // Specifications
  const specs = [];
  const seenK = new Set();
  const groupOf = el => {
    const g = el.closest('[class*="group" i], section, [class*="category" i]');
    const h = g && g.querySelector('h2, h3, h4, h5, [class*="group-title" i], [class*="category-title" i], [class*="title" i]');
    return h && !h.contains(el) ? norm(h.innerText).slice(0, 80) || null : null;
  };
  const add = (el, k, v) => {
    k = norm(k).replace(/:$/, ''); v = norm(v);
    if (!k || !v || k.length > 80 || v.length > 500 || k === v) return;
    const key = k.toLowerCase();
    if (seenK.has(key) || specs.length >= maxSpecs) return;
    seenK.add(key);
    specs.push({group: groupOf(el), key: k, value: v});
  };
  document.querySelectorAll('dt').forEach(dt => {
    const dd = dt.nextElementSibling;
    if (dd && dd.tagName === 'DD') add(dt, dt.innerText || dt.textContent, dd.innerText || dd.textContent);
  });
  document.querySelectorAll('tr').forEach(tr => {
    const th = tr.querySelector('th'); const tds = tr.querySelectorAll('td');
    if (th && tds.length === 1) add(tr, th.innerText || th.textContent, tds[0].innerText || tds[0].textContent);
    else if (!th && tds.length === 2) add(tr, tds[0].innerText || tds[0].textContent, tds[1].innerText || tds[1].textContent);
  });
  document.querySelectorAll('.row-title').forEach(t => {
    const v = t.parentElement && t.parentElement.querySelector('.row-value');
    if (v) add(t, t.innerText || t.textContent, v.innerText || v.textContent);
  });
  let containers = [...document.querySelectorAll('[id*="specification" i], [class*="specification" i], [data-testid*="spec" i], [class*="spec-" i], [id*="specs" i], [class*="specs" i]')];
  containers = containers.filter(c => !containers.some(o => o !== c && o.contains(c)));
  for (const c of containers) {
    for (const el of c.querySelectorAll('*')) {
      if (el.children.length !== 2) continue;
      const [a, b] = el.children;
      const ka = (a.innerText || a.textContent || '');
      const vb = (b.innerText || b.textContent || '');
      if (ka.trim().includes('\n') || a.children.length > 2) continue;
      add(el, ka, vb);
    }
  }
  const specLookup = {};
  for (const k of (specKeys || [])) {
    const hit = specs.find(s => s.key.toLowerCase() === String(k).toLowerCase());
    const i = lines.findIndex(t => t.toLowerCase() === String(k).toLowerCase());
    specLookup[k] = hit ? hit.value : (i >= 0 && lines[i + 1] ? lines[i + 1] : null);
  }
  const si = lines.findIndex(t => /^(specifications|specs)$/i.test(t));
  const specLines = specs.length ? [] : (si >= 0 ? lines.slice(si + 1, si + 61) : []);

  // Availability text (client technique: lines under "Availability" plus fulfillment phrases)
  const ai = lines.findIndex(t => /^availability$/i.test(t));
  const availability = ai >= 0 ? lines.slice(ai + 1, ai + 14) : [];
  const fulfillment = [...new Set(lines.filter(t => t.length < 160 && (
      /pickup (at|today|on|in|available|tomorrow)/i.test(t) || /available for pickup/i.test(t) ||
      /nearby store/i.test(t) || /order (now|by) for pickup/i.test(t) || /get it (today|tomorrow|by|on)/i.test(t) ||
      /ready (today|tomorrow|on|in)/i.test(t) || /free shipping|ships (by|in|to)|delivery/i.test(t) ||
      /^(sold out|not available|unavailable|coming soon)\b/i.test(t) || /only \d+ left/i.test(t))))].slice(0, 15);
  const soldOut = /\bsold out\b/i.test(lines.filter(t => t.length < 40).join('\n'));

  const h1 = document.querySelector('h1');
  return {
    title: norm(h1 ? h1.innerText : '') || (ldOut && ldOut.name) || norm(document.title.replace(/\s*-\s*Best Buy\s*$/i, '')),
    sku: (skuM && skuM[1]) || (ldOut && ldOut.sku) || null,
    model: (modelM && modelM[1]) || (ldOut && ldOut.model) || null,
    product_code: codeM ? codeM[1] : null,
    price: price || (ldOut && ldOut.price ? '$' + ldOut.price : null),
    was_price: was ? was[1].replace(/\s/g, '') : null,
    savings: save ? save[1].replace(/\s/g, '') : null,
    rating: rt ? parseFloat(rt[1]) : (ldOut ? ldOut.rating : null),
    review_count: rt ? parseInt(rt[2].replace(/,/g, ''), 10) : (ldOut ? ldOut.review_count : null),
    json_ld: ldOut,
    specs,
    spec_lookup: specLookup,
    spec_lines: specLines,
    availability_lines: availability,
    fulfillment_lines: fulfillment,
    sold_out_hint: soldOut,
    url: location.href.split('#')[0],
  };
}"##;

/// From bestbuy/search_products.py.
pub(super) const PDP_SUMMARY_JS: &str = r##"() => {
  const norm = s => (s || '').replace(/\s+/g, ' ').trim();
  const body = document.body ? document.body.innerText : '';
  const m = location.href.match(/\/sku\/(\d{5,9})/) || location.href.match(/[?&]skuId=(\d{5,9})/) || body.match(/SKU:\s*\n?\s*(\d{5,9})/);
  const pm = (norm((document.querySelector('[data-testid="customer-price"], .priceView-customer-price, [data-testid="price-block"]') || {}).innerText || '')).match(/\$[\d,]+(?:\.\d{2})?/);
  return {name: norm((document.querySelector('h1') || {}).innerText || document.title.replace(/\s*-\s*Best Buy\s*$/i, '')),
          sku: m ? m[1] : null, url: location.href.split(/[?#]/)[0], price: pm ? pm[0] : null};
}"##;

/// From bestbuy/get_reviews.py.
pub(super) const REVIEW_LINES_JS: &str = r##"({maxN, minR, maxR}) => {
  const lines = (document.body ? document.body.innerText : '').split('\n').map(s => s.trim()).filter(Boolean);
  const START = /^Rated\s+(\d(?:\.\d)?)\s+out of\s+5\s+stars?$/i;
  const DATE = /((?:jan|feb|mar|apr|may|jun|jul|aug|sep|sept|oct|nov|dec)[a-z]*\.?\s+\d{1,2},\s+\d{4}|\d{1,2}\/\d{1,2}\/\d{2,4}|\d+\s+(?:minute|hour|day|week|month|year)s?\s+ago)/i;
  const META = /^(verified purchase|i would (not )?recommend|would (not )?recommend|owned for|posted|this review (is|was) from|reviewed (in|at)|show more|read more|see more|report|helpful|unhelpful|\d+ (people|person) found)/i;
  const starts = [];
  lines.forEach((t, i) => { if (START.test(t)) starts.push(i); });
  const out = [];
  for (let s = 0; s < starts.length && out.length < maxN; s++) {
    const i = starts[s];
    const end = s + 1 < starts.length ? starts[s + 1] : Math.min(lines.length, i + 30);
    const rating = parseFloat(lines[i].match(START)[1]);
    if (rating < minR || rating > maxR) continue;
    let block = lines.slice(i + 1, end);
    const h = block.findIndex(t => /^(helpful|was this review helpful)/i.test(t));
    if (h >= 0) block = block.slice(0, h);
    const title = block[0] || '';
    const dateLine = block.find(t => t.length < 100 && DATE.test(t));
    const authorLine = block.slice(1, 4).find(t => t.length < 60 && !META.test(t) && t !== dateLine) || null;
    const text = block.slice(1).filter(t => t !== dateLine && t !== authorLine && !META.test(t)).join(' ');
    out.push({
      rating, title,
      author: authorLine,
      date: dateLine ? dateLine.match(DATE)[1] : null,
      text: text.slice(0, 4000),
      verified_purchase: block.some(t => /verified purchase/i.test(t)),
      recommended: block.some(t => /^i would recommend/i.test(t)) ? true : (block.some(t => /^i would not recommend/i.test(t)) ? false : null),
    });
  }
  return {found: starts.length, reviews: out};
}"##;

/// From bestbuy/search_products.py.
pub(super) const SEARCH_CARDS_JS: &str = r##"(maxN) => {
  const norm = s => (s || '').replace(/\s+/g, ' ').trim();
  const MONEY = /\$\s?[\d,]+(?:\.\d{2})?/;
  const money = s => { const m = (s || '').match(MONEY); return m ? m[0].replace(/\s/g, '') : null; };
  const num = s => s ? parseFloat(String(s).replace(/[$,]/g, '')) : null;
  const skuFrom = s => {
    if (!s) return null;
    const m = s.match(/\/sku\/(\d{5,9})/) || s.match(/[?&]skuId=(\d{5,9})/) || s.match(/\/(\d{6,9})\.p(?:[?#]|$)/);
    return m ? m[1] : null;
  };
  const priceInfo = (el, fallbackText) => {
    const text = el ? (el.innerText || '') : '';
    let price = null;
    const hidden = text.match(/(?:current price is|your price for this item is)\s*(\$\s?[\d,]+(?:\.\d{2})?)/i);
    if (hidden) price = hidden[1].replace(/\s/g, '');
    if (!price) {
      let skipNext = false;
      for (const raw of text.split('\n')) {
        const line = raw.trim();
        if (!line) continue;
        if (/^(was|comp\.?\s*value|reg(ular)?\.?|save|original|list price)\b/i.test(line)) { if (!MONEY.test(line)) skipNext = true; continue; }
        if (skipNext) { skipNext = false; continue; }
        const m = money(line);
        if (m) { price = m; break; }
      }
    }
    if (!price) price = money(fallbackText);
    const was = text.match(/(?:was|comp\.?\s*value:?|reg(?:ular)?\.?)\s*(\$\s?[\d,]+(?:\.\d{2})?)/i);
    const save = text.match(/save\s*(\$\s?[\d,]+(?:\.\d{2})?)/i);
    return {price, was_price: was ? was[1].replace(/\s/g, '') : null, savings: save ? save[1].replace(/\s/g, '') : null};
  };
  const out = [];
  const seen = new Map();
  for (const c of document.querySelectorAll('.list-item, .product-list-item, .sku-block, .sku-item, li[data-sku-id]')) {
    const anchors = [...c.querySelectorAll('a.sku-title, .sku-title a, .sku-block-content-title a, h2 a, h4 a, a[href*="/product/"], a[href*="/site/"][href*=".p"]')];
    const a = anchors.find(x => norm(x.innerText) && !/^rating\b/i.test(norm(x.innerText))) || anchors[0];
    if (!a || !a.href) continue;
    const titleEl = c.querySelector('.nc-product-title, .sku-title, .sku-header');
    const name = norm(titleEl ? titleEl.innerText : a.innerText);
    if (!name) continue;
    const url = a.href.split(/[?#]/)[0];
    const skuAttr = c.getAttribute('data-sku-id') || (c.querySelector('[data-sku-id]') || {getAttribute: () => null}).getAttribute('data-sku-id');
    const img = c.querySelector('img');
    const imgSku = img && (img.getAttribute('src') || '').match(/\/products\/\d+\/(\d{5,9})[_.]/);
    const sku = skuAttr || skuFrom(a.href) || (imgSku ? imgSku[1] : null);
    const key = sku || url;
    const cardText = c.innerText || '';
    const sponsored = /\bsponsored\b/i.test(cardText) || !!c.closest('[class*="sponsor" i], [data-testid*="sponsor" i]');
    const notReviewed = /not yet reviewed/i.test(cardText);
    const rt = cardText.match(/Rat(?:ing|ed)\s*([\d.]+)\s*out of\s*5\s*stars?(?:\s*with\s*([\d,]+)\s*reviews?)?/i);
    const grid = cardText.match(/(?:^|\n)\s*([1-5](?:\.\d)?)\s*\n\s*\(([\d,]+)\s*reviews?\)/i);
    const countOnly = cardText.match(/\(([\d,]+)(?:\s*reviews?)?\)/i);
    const starEl = c.querySelector('.c-ratings-reviews [style*="width"], .c-stars-container[style*="width"]');
    const starPct = starEl ? (starEl.getAttribute('style') || '').match(/width:\s*(?:calc\()?\s*(\d+(?:\.\d+)?)%/) : null;
    let rating = rt ? parseFloat(rt[1]) : (grid ? parseFloat(grid[1]) : null);
    if (rating == null && starPct) rating = Math.round(parseFloat(starPct[1]) / 2) / 10;
    let reviewCount = rt && rt[2] ? rt[2] : (grid ? grid[2] : (countOnly ? countOnly[1] : null));
    reviewCount = reviewCount != null ? parseInt(String(reviewCount).replace(/,/g, ''), 10) : null;
    const pb = c.querySelector('[data-testid="customer-price"], .priceView-customer-price, [data-testid="price-block"], [class*="price-block"], [class*="priceView"]');
    const p = priceInfo(pb, cardText);
    const code = url.match(/\/product\/[^/]+\/([A-Z0-9]{6,14})(?:\/|$)/);
    const fulfillment = [...new Set(cardText.split('\n').map(s => s.trim())
      .filter(t => t.length > 3 && t.length < 120 && /pickup|ready (today|tomorrow|on)|get it|shipping|delivery|sold out|unavailable|coming soon|check stores/i.test(t)))].slice(0, 5);
    const item = {
      name: name.slice(0, 200),
      sku,
      product_code: code ? code[1] : null,
      url,
      price: p.price,
      price_value: num(p.price),
      was_price: p.was_price,
      savings: p.savings,
      rating: notReviewed ? null : rating,
      review_count: notReviewed ? 0 : reviewCount,
      sponsored,
      fulfillment,
      image: img ? (img.getAttribute('src') || null) : null,
    };
    if (seen.has(key)) {
      // Same product shown twice (sponsored carousel + organic grid): merge the copies.
      // It counts as organic if any copy is, and missing fields are filled from the other copy.
      const prev = out[seen.get(key)];
      prev.sponsored = prev.sponsored && item.sponsored;
      for (const [k, v] of Object.entries(item)) {
        const empty = prev[k] == null || (Array.isArray(prev[k]) && !prev[k].length);
        if (empty && v != null && !(Array.isArray(v) && !v.length)) prev[k] = v;
      }
      continue;
    }
    out.push(item);
    seen.set(key, out.length - 1);
    if (out.length >= maxN) break;
  }
  const nextEl = document.querySelector('a.sku-list-page-next[href]:not(.disabled), a[aria-label*="next page" i]:not([aria-disabled="true"]), a[rel="next"]');
  const bodyText = document.body ? document.body.innerText : '';
  const noResults = /didn.t find anything|no results (found )?for|0 results/i.test(bodyText.slice(0, 6000));
  const countM = bodyText.match(/([\d,]+)\s+(?:items|results)\b/i);
  return {items: out, card_count: document.querySelectorAll('.list-item, .product-list-item, .sku-block, .sku-item, li[data-sku-id]').length,
          has_next: nextEl ? true : null, no_results: noResults, result_count_text: countM ? countM[0] : null};
}"##;
