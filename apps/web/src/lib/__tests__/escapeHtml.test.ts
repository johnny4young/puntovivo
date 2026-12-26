import { describe, expect, it } from 'vitest';
import { escapeHtml } from '../escapeHtml';

describe('escapeHtml', () => {
  it('escapa todos los caracteres especiales de HTML', () => {
    expect(escapeHtml(`<script>alert("x" & 'y')</script>`)).toBe(
      '&lt;script&gt;alert(&quot;x&quot; &amp; &#39;y&#39;)&lt;/script&gt;'
    );
  });

  it('conserva texto plano y cadenas vacías sin alteraciones', () => {
    expect(escapeHtml('')).toBe('');
    expect(escapeHtml('Factura 1024 · Sede Norte')).toBe('Factura 1024 · Sede Norte');
  });
});
