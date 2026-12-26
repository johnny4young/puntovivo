import { useState } from 'react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { render, screen } from '@/test/utils';
import { Menu, MenuCheckboxItem, MenuItem, MenuSeparator } from './Menu';

function ActionsMenu({ onSelect = vi.fn() }: { onSelect?: (action: string) => void }) {
  const [pinned, setPinned] = useState(false);
  return (
    <>
      <Menu trigger={<button type="button">Acciones</button>}>
        <MenuItem onSelect={() => onSelect('duplicar')}>Duplicar</MenuItem>
        <MenuItem onSelect={() => onSelect('archivar')} disabled>
          Archivar
        </MenuItem>
        <MenuItem onSelect={() => onSelect('exportar')}>Exportar</MenuItem>
        <MenuSeparator />
        <MenuCheckboxItem checked={pinned} onCheckedChange={setPinned}>
          Fijar
        </MenuCheckboxItem>
      </Menu>
      <button type="button">Afuera</button>
    </>
  );
}

describe('Menu', () => {
  it('opens from its trigger, runs the chosen action and closes', async () => {
    const user = userEvent.setup();
    const onSelect = vi.fn();
    render(<ActionsMenu onSelect={onSelect} />);

    const trigger = screen.getByRole('button', { name: 'Acciones' });
    expect(trigger).toHaveAttribute('aria-haspopup', 'menu');
    expect(trigger).toHaveAttribute('aria-expanded', 'false');

    await user.click(trigger);
    expect(trigger).toHaveAttribute('aria-expanded', 'true');
    expect(screen.getByRole('menu', { name: 'Acciones' })).toBeInTheDocument();

    await user.click(screen.getByRole('menuitem', { name: 'Exportar' }));
    expect(onSelect).toHaveBeenCalledWith('exportar');
    expect(screen.queryByRole('menu')).not.toBeInTheDocument();
    expect(trigger).toHaveFocus();
  });

  it('moves through enabled items with the keyboard and returns focus on Escape', async () => {
    const user = userEvent.setup();
    render(<ActionsMenu />);

    const trigger = screen.getByRole('button', { name: 'Acciones' });
    trigger.focus();
    await user.keyboard('{ArrowDown}');
    expect(screen.getByRole('menuitem', { name: 'Duplicar' })).toHaveFocus();

    // Archivar is disabled, so the next stop is Exportar.
    await user.keyboard('{ArrowDown}');
    expect(screen.getByRole('menuitem', { name: 'Exportar' })).toHaveFocus();

    await user.keyboard('{End}');
    expect(screen.getByRole('menuitemcheckbox', { name: 'Fijar' })).toHaveFocus();
    await user.keyboard('{ArrowDown}');
    expect(screen.getByRole('menuitem', { name: 'Duplicar' })).toHaveFocus();

    await user.keyboard('e');
    expect(screen.getByRole('menuitem', { name: 'Exportar' })).toHaveFocus();

    await user.keyboard('{Escape}');
    expect(screen.queryByRole('menu')).not.toBeInTheDocument();
    expect(trigger).toHaveFocus();
  });

  it('keeps the menu open while a checkbox item toggles', async () => {
    const user = userEvent.setup();
    render(<ActionsMenu />);

    await user.click(screen.getByRole('button', { name: 'Acciones' }));
    const pin = screen.getByRole('menuitemcheckbox', { name: 'Fijar' });
    expect(pin).not.toBeChecked();

    await user.click(pin);
    expect(screen.getByRole('menuitemcheckbox', { name: 'Fijar' })).toBeChecked();
    expect(screen.getByRole('menu')).toBeInTheDocument();
  });

  it('closes on a press outside without stealing the focus', async () => {
    const user = userEvent.setup();
    render(<ActionsMenu />);

    await user.click(screen.getByRole('button', { name: 'Acciones' }));
    const outside = screen.getByRole('button', { name: 'Afuera' });
    await user.click(outside);

    expect(screen.queryByRole('menu')).not.toBeInTheDocument();
    expect(outside).toHaveFocus();
  });

  it('claims Escape so an enclosing dialog does not close with it', async () => {
    const user = userEvent.setup();
    const dialogEscape = vi.fn();
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape' && !event.defaultPrevented) dialogEscape();
    };
    document.addEventListener('keydown', onKeyDown);
    render(<ActionsMenu />);

    await user.click(screen.getByRole('button', { name: 'Acciones' }));
    await user.keyboard('{Escape}');
    expect(screen.queryByRole('menu')).not.toBeInTheDocument();
    expect(dialogEscape).not.toHaveBeenCalled();

    await user.keyboard('{Escape}');
    expect(dialogEscape).toHaveBeenCalledOnce();
    document.removeEventListener('keydown', onKeyDown);
  });
});
