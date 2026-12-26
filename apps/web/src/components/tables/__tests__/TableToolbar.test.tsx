import { describe, expect, it, vi } from 'vitest';
import userEvent from '@testing-library/user-event';
import { render, screen } from '@/test/utils';
import { TableToolbar, type TableToolbarProps } from '../TableToolbar';

function renderToolbar(overrides: Partial<TableToolbarProps> = {}) {
  const props: TableToolbarProps = {
    columns: [
      { key: 'register', header: 'Register' },
      { key: 'operator', header: 'Operator' },
    ],
    visibleColumns: new Set(['register', 'operator']),
    onToggleColumn: vi.fn(),
    onShowAllColumns: vi.fn(),
    ...overrides,
  };

  return { ...render(<TableToolbar {...props} />), props };
}

describe('TableToolbar', () => {
  it('clears a controlled search through the compact shared icon button', async () => {
    const user = userEvent.setup();
    const onSearchChange = vi.fn();
    renderToolbar({ searchValue: 'register 04', onSearchChange });

    const clearButton = screen.getByRole('button', { name: 'Clear search' });
    expect(clearButton).toHaveAttribute('type', 'button');
    expect(clearButton).toHaveClass('btn-ghost', 'btn-icon', 'h-8', 'w-8');

    await user.click(clearButton);

    expect(onSearchChange).toHaveBeenCalledWith('');
  });

  it('opens the export menu and invokes the selected export action', async () => {
    const user = userEvent.setup();
    const onExportCSV = vi.fn();
    renderToolbar({ showSearch: false, onExportCSV });

    const exportTrigger = screen.getByRole('button', { name: 'Export' });
    expect(exportTrigger).toHaveClass('btn-outline', 'min-h-9');
    await user.click(exportTrigger);
    expect(exportTrigger).toHaveAttribute('aria-expanded', 'true');
    await user.click(screen.getByRole('menuitem', { name: /Export as CSV/ }));

    expect(onExportCSV).toHaveBeenCalledOnce();
    expect(screen.queryByRole('menuitem', { name: /Export as CSV/ })).not.toBeInTheDocument();
  });

  it.each(['Toggle Columns', 'Export'])(
    'opens the %s menu from the left edge of its button',
    async name => {
      const user = userEvent.setup();
      renderToolbar({ showSearch: false, onExportCSV: vi.fn() });

      await user.click(screen.getByRole('button', { name }));

      expect(screen.getByRole('menu').closest('.pv-popover')).toHaveAttribute(
        'data-placement',
        'bottom-start'
      );
    }
  );

  it('toggles columns without closing the menu and recovers them all in one action', async () => {
    const user = userEvent.setup();
    const onShowAllColumns = vi.fn();
    const onToggleColumn = vi.fn();
    renderToolbar({
      showSearch: false,
      onShowAllColumns,
      onToggleColumn,
      visibleColumns: new Set(['register']),
    });

    await user.click(screen.getByRole('button', { name: 'Toggle Columns' }));
    expect(screen.getByRole('menuitemcheckbox', { name: 'Register' })).toBeChecked();
    const operator = screen.getByRole('menuitemcheckbox', { name: 'Operator' });
    expect(operator).not.toBeChecked();

    await user.click(operator);
    expect(onToggleColumn).toHaveBeenCalledWith('operator');
    expect(screen.getByRole('menu')).toBeInTheDocument();

    await user.click(screen.getByRole('menuitem', { name: 'Show all columns' }));
    expect(onShowAllColumns).toHaveBeenCalledOnce();
    expect(screen.queryByRole('menu')).not.toBeInTheDocument();
  });
});
