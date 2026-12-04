import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { useRef, useState } from 'react';
import { describe, expect, it } from 'vitest';

import { render } from '@/test/utils';
import { ImportSourcePanel } from './ImportSourcePanel';
import type { ParsedImportFile } from './fileParser';

function Harness({ withPrimaryAction }: { withPrimaryAction: boolean }) {
  const inputRef = useRef<HTMLInputElement>(null);
  const [file, setFile] = useState<ParsedImportFile | null>(null);
  return (
    <>
      <ImportSourcePanel
        file={file}
        fileError={null}
        inputRef={inputRef}
        isBusy={false}
        isParsing={false}
        onFile={selected =>
          setFile({
            sourceName: selected.name,
            headers: ['Name'],
            rows: [{ rowNumber: 2, values: { Name: 'Coffee' } }],
          })
        }
        onReset={() => setFile(null)}
      />
      {file && withPrimaryAction ? (
        <button type="button" data-import-primary-action>
          Next step
        </button>
      ) : null}
    </>
  );
}

async function pasteCells(user: ReturnType<typeof userEvent.setup>) {
  await user.click(screen.getByTestId('data-import-paste-toggle'));
  await user.click(screen.getByRole('textbox'));
  await user.paste('Name\nCoffee\n');
}

describe('ImportSourcePanel paste focus', () => {
  it('moves focus to the next primary action when pasted cells load', async () => {
    const user = userEvent.setup();
    render(<Harness withPrimaryAction />);
    await pasteCells(user);
    await waitFor(() => expect(screen.getByRole('button', { name: 'Next step' })).toHaveFocus());
  });

  it('falls back to the paste toggle when no primary action is rendered', async () => {
    const user = userEvent.setup();
    render(<Harness withPrimaryAction={false} />);
    await pasteCells(user);
    await waitFor(() => expect(screen.getByTestId('data-import-paste-toggle')).toHaveFocus());
  });
});
