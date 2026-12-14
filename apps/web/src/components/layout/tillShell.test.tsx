import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { expect, it } from 'vitest';
import { TILL_QUERY } from './tillShell';

it('matches the till: variant, so the hook and the styles switch together', () => {
  const theme = readFileSync(resolve(__dirname, '../../styles/theme.css'), 'utf8').replace(
    /\s+/g,
    ' '
  );
  for (const query of TILL_QUERY.split(', ')) expect(theme).toContain(query);
});
