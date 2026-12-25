import userEvent from '@testing-library/user-event';
import { render, screen } from '@/test/utils';
import { beforeAll, describe, expect, it, vi } from 'vitest';
import { Select } from './Select';

const options = [{ value: 'main', label: 'Main branch' }];

describe('Select trigger name', () => {
  it('includes the selected option after an aria-label', () => {
    render(<Select aria-label="Site" options={options} value="main" />);
    expect(screen.getByRole('button', { name: 'Site: Main branch' })).toBeInTheDocument();
  });

  it('includes the placeholder after an aria-label when nothing is selected', () => {
    render(<Select aria-label="Site" options={options} placeholder="Pick one" />);
    expect(screen.getByRole('button', { name: 'Site: Pick one' })).toBeInTheDocument();
  });

  it('leaves the name to the visible label when one is rendered', () => {
    render(<Select label="Site" aria-label="Ignored" options={options} value="main" />);
    expect(screen.getByRole('button', { name: 'Site' })).not.toHaveAttribute('aria-label');
  });

  it('leaves the name to the visible text without a label', () => {
    render(<Select options={options} value="main" />);
    expect(screen.getByRole('button', { name: 'Main branch' })).not.toHaveAttribute('aria-label');
  });

  it('uses the AA placeholder ink token when nothing is selected', () => {
    render(<Select aria-label="Site" options={options} placeholder="Pick one" />);
    const placeholder = screen.getByText('Pick one');
    expect(placeholder).toHaveClass('text-fg3');
    expect(placeholder).not.toHaveClass('text-secondary-400');
  });
});

describe('Select listbox', () => {
  beforeAll(() => {
    // jsdom has no layout, so it leaves scrollIntoView undefined.
    Element.prototype.scrollIntoView = vi.fn();
  });

  const sites = [
    { value: 'norte', label: 'Sede Norte' },
    { value: 'centro', label: 'Sede Centro' },
    { value: 'bodega', label: 'Bodega' },
  ];

  it('opens on the selected option and picks with the keyboard', async () => {
    const user = userEvent.setup();
    const onChange = vi.fn();
    render(<Select aria-label="Sede" options={sites} value="centro" onChange={onChange} />);

    const trigger = screen.getByRole('button', { name: 'Sede: Sede Centro' });
    trigger.focus();
    await user.keyboard('{ArrowDown}');

    const listbox = screen.getByRole('listbox');
    expect(trigger).toHaveAttribute('aria-controls', listbox.id);
    expect(trigger).toHaveAttribute(
      'aria-activedescendant',
      screen.getByRole('option', { name: 'Sede Centro' }).id
    );

    await user.keyboard('{Home}{Enter}');
    expect(onChange).toHaveBeenCalledWith('norte');
    expect(screen.queryByRole('listbox')).not.toBeInTheDocument();
  });

  it('jumps to the option that matches the typed letters', async () => {
    const user = userEvent.setup();
    const onChange = vi.fn();
    render(<Select aria-label="Sede" options={sites} value="norte" onChange={onChange} />);

    screen.getByRole('button', { name: 'Sede: Sede Norte' }).focus();
    await user.keyboard('{ArrowDown}bo{Enter}');

    expect(onChange).toHaveBeenCalledWith('bodega');
  });

  it('takes the spaces of a name as part of the search', async () => {
    const user = userEvent.setup();
    const onChange = vi.fn();
    render(<Select aria-label="Sede" options={sites} value="bodega" onChange={onChange} />);

    screen.getByRole('button', { name: 'Sede: Bodega' }).focus();
    await user.keyboard('{ArrowDown}sede c');
    expect(onChange).not.toHaveBeenCalled();

    await user.keyboard('{Enter}');
    expect(onChange).toHaveBeenCalledExactlyOnceWith('centro');
  });

  it('ignores letters while closed and a key that something else claimed', async () => {
    const user = userEvent.setup();
    const onChange = vi.fn();
    render(<Select aria-label="Sede" options={sites} value="norte" onChange={onChange} />);

    const trigger = screen.getByRole('button', { name: 'Sede: Sede Norte' });
    trigger.focus();
    await user.keyboard('b');
    expect(screen.queryByRole('listbox')).not.toBeInTheDocument();

    // The register's scanner listener claims the Enter that ends a scan.
    const claimEnter = (event: KeyboardEvent) => event.preventDefault();
    await user.keyboard('{ArrowDown}b');
    document.addEventListener('keydown', claimEnter, true);
    trigger.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true })
    );
    document.removeEventListener('keydown', claimEnter, true);
    expect(onChange).not.toHaveBeenCalled();
  });

  it('closes from its label instead of reopening', async () => {
    const user = userEvent.setup();
    render(<Select label="Sede" options={sites} value="norte" />);

    await user.click(screen.getByRole('button', { name: 'Sede' }));
    expect(screen.getByRole('listbox')).toBeInTheDocument();
    await user.click(screen.getByText('Sede'));
    expect(screen.queryByRole('listbox')).not.toBeInTheDocument();
  });

  it('closes on Escape and on a press outside', async () => {
    const user = userEvent.setup();
    render(
      <>
        <Select aria-label="Sede" options={sites} value="norte" />
        <button type="button">Afuera</button>
      </>
    );

    const trigger = screen.getByRole('button', { name: 'Sede: Sede Norte' });
    await user.click(trigger);
    expect(screen.getByRole('listbox')).toBeInTheDocument();
    await user.keyboard('{Escape}');
    expect(screen.queryByRole('listbox')).not.toBeInTheDocument();

    await user.click(trigger);
    await user.click(screen.getByRole('button', { name: 'Afuera' }));
    expect(screen.queryByRole('listbox')).not.toBeInTheDocument();
  });
});
