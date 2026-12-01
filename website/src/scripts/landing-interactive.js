// Lightweight client interactivity for the landing POS showcase and alerts inbox.
// Initial state matches the server-rendered HTML so both work with JS disabled.

const posRoot = document.querySelector('[data-pos-demo]');

if (posRoot) {
  const lang = posRoot.getAttribute('data-lang') || 'es';
  const sep = lang === 'en' ? ',' : '.';
  const countTpl = posRoot.getAttribute('data-count-tpl') || '4 items · {{units}} units';
  const items = [...posRoot.querySelectorAll('[data-pos-item]')];
  const payButtons = [...posRoot.querySelectorAll('[data-pos-pay]')];
  const chargeBtn = posRoot.querySelector('[data-pos-charge]');
  const chargeLabel = posRoot.querySelector('[data-pos-charge-label]');
  const countEl = posRoot.querySelector('[data-pos-count]');
  const discRowEl = posRoot.querySelector('[data-pos-disc-row]');
  const subtotalEl = posRoot.querySelector('[data-pos-subtotal]');
  const discountEl = posRoot.querySelector('[data-pos-discount]');
  const taxEl = posRoot.querySelector('[data-pos-tax]');
  const grandEl = posRoot.querySelector('[data-pos-grand]');
  const saleIds = [...posRoot.querySelectorAll('[data-pos-sale-id]')];

  let saleNum = Number(posRoot.getAttribute('data-sale-num') || '2841');
  let chargeTimer = null;

  const fmt = n => String(n).replace(/\B(?=(\d{3})+(?!\d))/g, sep);

  function renderTotals() {
    let subtotal = 0;
    let totalUnits = 0;

    for (const row of items) {
      const unit = Number(row.getAttribute('data-unit-price') || '0');
      const qty = Number(row.getAttribute('data-qty') || '1');
      const lineTotal = unit * qty;
      subtotal += lineTotal;
      totalUnits += qty;

      const qtyEl = row.querySelector('[data-pos-qty]');
      const priceEl = row.querySelector('[data-pos-price]');
      if (qtyEl) qtyEl.textContent = `×\u00a0${qty}`;
      if (priceEl) priceEl.textContent = `$\u00a0${fmt(lineTotal)}`;
    }

    const discount = Math.round(subtotal * 0.03);
    const taxable = subtotal - discount;
    const tax = Math.floor(taxable * 0.19);
    const grand = taxable + tax;

    if (countEl) countEl.textContent = countTpl.replace('{{units}}', String(totalUnits));
    if (discRowEl) discRowEl.textContent = `−$\u00a0${fmt(discount)}`;
    if (subtotalEl) subtotalEl.textContent = `$\u00a0${fmt(subtotal)}`;
    if (discountEl) discountEl.textContent = `−$\u00a0${fmt(discount)}`;
    if (taxEl) taxEl.textContent = `$\u00a0${fmt(tax)}`;

    if (grandEl) {
      const formatted = fmt(grand);
      const splitAt = formatted.lastIndexOf(sep);
      grandEl.textContent = '';
      if (splitAt > -1) {
        grandEl.append(`$${formatted.slice(0, splitAt)}`);
        const em = document.createElement('em');
        em.textContent = formatted.slice(splitAt);
        grandEl.append(em);
      } else {
        grandEl.textContent = `$${formatted}`;
      }
    }
  }

  items.forEach(row => {
    row.addEventListener('click', () => {
      const current = Number(row.getAttribute('data-qty') || '1');
      const next = current >= 9 ? 1 : current + 1;
      row.setAttribute('data-qty', String(next));
      items.forEach(el => el.classList.toggle('high', el === row));
      renderTotals();
    });
  });

  payButtons.forEach(btn => {
    btn.addEventListener('click', () => {
      payButtons.forEach(el => {
        const active = el === btn;
        el.classList.toggle('on', active);
        el.setAttribute('aria-pressed', active ? 'true' : 'false');
      });
    });
  });

  if (chargeBtn && chargeLabel) {
    const idleLabel = chargeBtn.getAttribute('data-idle-label') || chargeLabel.textContent;
    const paidLabel = chargeBtn.getAttribute('data-paid-label') || idleLabel;

    chargeBtn.addEventListener('click', () => {
      saleNum += 1;
      const nextId = `PV-${String(saleNum).padStart(6, '0')}`;
      saleIds.forEach(el => {
        el.textContent = nextId;
      });
      chargeBtn.classList.add('is-paid');
      chargeLabel.textContent = `${paidLabel} ✓`;
      if (chargeTimer) clearTimeout(chargeTimer);
      chargeTimer = setTimeout(() => {
        chargeBtn.classList.remove('is-paid');
        chargeLabel.textContent = idleLabel;
      }, 1600);
    });
  }
}

const alertsRoot = document.querySelector('[data-alerts-demo]');

if (alertsRoot) {
  let periods = {};
  try {
    periods = JSON.parse(alertsRoot.getAttribute('data-periods') || '{}');
  } catch {
    periods = {};
  }

  const periodButtons = [...alertsRoot.querySelectorAll('[data-alerts-period]')];
  const rows = [...alertsRoot.querySelectorAll('[data-alert-scope]')];
  const badgeEl = alertsRoot.querySelector('[data-alerts-badge]');
  const salesLabelEl = alertsRoot.querySelector('[data-alerts-sales-label]');
  const salesValEl = alertsRoot.querySelector('[data-alerts-sales-val]');
  const salesDeltaEl = alertsRoot.querySelector('[data-alerts-sales-delta]');
  const ticketsEl = alertsRoot.querySelector('[data-alerts-tickets]');
  const pendingEl = alertsRoot.querySelector('[data-alerts-pending]');

  function applyPeriod(period) {
    const data = periods[period];
    if (data) {
      if (badgeEl) badgeEl.textContent = data.badgeAlerts;
      if (salesLabelEl) salesLabelEl.textContent = data.salesLabel;
      if (salesValEl) salesValEl.textContent = data.salesValue;
      if (salesDeltaEl) salesDeltaEl.textContent = data.salesDelta;
      if (ticketsEl) ticketsEl.textContent = data.tickets;
      if (pendingEl) pendingEl.textContent = data.pending;
    }

    periodButtons.forEach(btn => {
      const active = btn.getAttribute('data-alerts-period') === period;
      btn.classList.toggle('on', active);
      btn.setAttribute('aria-pressed', active ? 'true' : 'false');
    });

    rows.forEach(row => {
      const scopes = (row.getAttribute('data-alert-scope') || '').split(/\s+/);
      row.hidden = !scopes.includes(period);
    });
  }

  periodButtons.forEach(btn => {
    btn.addEventListener('click', () => {
      const period = btn.getAttribute('data-alerts-period');
      if (period) applyPeriod(period);
    });
  });
}
