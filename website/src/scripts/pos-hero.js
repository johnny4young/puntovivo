// Interactive POS hero console: increments sample line items and toggles active tender method.

const isEn = document.documentElement.lang?.startsWith('en');
const fmtMoney = n =>
  (isEn ? '$' : '$ ') + Math.round(n).toLocaleString(isEn ? 'en-US' : 'es-CO');

for (const root of document.querySelectorAll('[data-pos-hero]')) {
  const itemBtns = [...root.querySelectorAll('[data-pos-item]')];
  const payBtns = [...root.querySelectorAll('[data-pay-btn]')];
  const subEl = root.querySelector('[data-pos-subtotal]');
  const taxEl = root.querySelector('[data-pos-tax]');
  const totEl = root.querySelector('[data-pos-total]');

  const recalc = () => {
    let total = 0;
    for (const btn of itemBtns) {
      const price = Number(btn.dataset.price || 0);
      const qty = Number(btn.dataset.qty || 0);
      const line = price * qty;
      total += line;
      const qtyOut = btn.querySelector('[data-qty-out]');
      const totOut = btn.querySelector('[data-total-out]');
      if (qtyOut) qtyOut.textContent = `× ${qty}`;
      if (totOut) totOut.textContent = fmtMoney(line);
    }
    const sub = Math.round(total / 1.19);
    const tax = total - sub;
    if (subEl) subEl.textContent = fmtMoney(sub);
    if (taxEl) taxEl.textContent = fmtMoney(tax);
    if (totEl) totEl.textContent = fmtMoney(total);
  };

  for (const btn of itemBtns) {
    btn.addEventListener('click', () => {
      const next = (Number(btn.dataset.qty || 1) % 9) + 1;
      btn.dataset.qty = String(next);
      recalc();
    });
  }

  for (const btn of payBtns) {
    btn.addEventListener('click', () => {
      for (const other of payBtns) {
        other.setAttribute('aria-pressed', String(other === btn));
      }
    });
  }
}
