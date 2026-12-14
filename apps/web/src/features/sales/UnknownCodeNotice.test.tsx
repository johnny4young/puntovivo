import { describe, expect, it, vi } from 'vitest';
import userEvent from '@testing-library/user-event';
import { render, screen } from '@/test/utils';
import { UnknownCodeNotice } from './UnknownCodeNotice';

describe('UnknownCodeNotice', () => {
  it('names the code and offers each way out', async () => {
    const props = { onSearch: vi.fn(), onCreate: vi.fn(), onDismiss: vi.fn() };
    render(<UnknownCodeNotice code="7790000000003" {...props} />);
    expect(screen.getByRole('alert')).toHaveTextContent('7790000000003');

    const user = userEvent.setup();
    await user.click(screen.getByTestId('sales-unknown-code-search'));
    await user.click(screen.getByTestId('sales-unknown-code-create'));
    await user.click(screen.getByTestId('sales-unknown-code-dismiss'));
    for (const handler of Object.values(props)) expect(handler).toHaveBeenCalledOnce();
  });

  it('hides product creation from roles that cannot create', () => {
    render(<UnknownCodeNotice code="7790000000003" onSearch={vi.fn()} onDismiss={vi.fn()} />);
    expect(screen.queryByTestId('sales-unknown-code-create')).not.toBeInTheDocument();
  });
});
