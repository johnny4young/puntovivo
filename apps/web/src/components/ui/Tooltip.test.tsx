import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen, waitFor } from '@/test/utils';
import { Tooltip } from './Tooltip';

describe('Tooltip', () => {
  it('describes the control on hover and goes away when the pointer leaves', async () => {
    const user = userEvent.setup();
    render(
      <Tooltip content="Agrega el producto al ticket">
        <button type="button">Agregar</button>
      </Tooltip>
    );

    const trigger = screen.getByRole('button', { name: 'Agregar' });
    expect(screen.queryByRole('tooltip')).not.toBeInTheDocument();

    await user.hover(trigger);
    const hint = await screen.findByRole('tooltip');
    expect(hint).toHaveTextContent('Agrega el producto al ticket');
    expect(trigger).toHaveAttribute('aria-describedby', hint.id);

    await user.unhover(trigger);
    await waitFor(() => expect(screen.queryByRole('tooltip')).not.toBeInTheDocument());
    expect(trigger).not.toHaveAttribute('aria-describedby');
  });

  it('opens on keyboard focus and closes with Escape', async () => {
    const user = userEvent.setup();
    render(
      <Tooltip content="Cobrar" shortcut="F1">
        <button type="button">Cobrar venta</button>
      </Tooltip>
    );

    await user.tab();
    const hint = await screen.findByRole('tooltip');
    expect(hint).toHaveTextContent('F1');

    await user.keyboard('{Escape}');
    expect(screen.queryByRole('tooltip')).not.toBeInTheDocument();
  });

  it('does not describe a control whose name it repeats', async () => {
    const user = userEvent.setup();
    render(
      <Tooltip content="Editar">
        <button type="button" aria-label="Editar" />
      </Tooltip>
    );

    const trigger = screen.getByRole('button', { name: 'Editar' });
    await user.hover(trigger);
    await screen.findByRole('tooltip');
    expect(trigger).not.toHaveAttribute('aria-describedby');
  });

  it('keeps the handlers and ref of the control it wraps', async () => {
    const user = userEvent.setup();
    const seen: string[] = [];
    let node: HTMLButtonElement | null = null;
    render(
      <Tooltip content="Imprimir">
        <button
          type="button"
          ref={element => {
            node = element;
          }}
          onFocus={() => seen.push('focus')}
          onPointerEnter={() => seen.push('enter')}
        >
          Imprimir recibo
        </button>
      </Tooltip>
    );

    await user.hover(screen.getByRole('button'));
    await user.tab();
    expect(seen).toEqual(['enter', 'focus']);
    expect(node).toBeInstanceOf(HTMLButtonElement);
  });

  it('survives the scroll that reveals its control and closes once it is out of sight', async () => {
    const user = userEvent.setup();
    render(
      <Tooltip content="Siguiente">
        <button type="button">Página</button>
      </Tooltip>
    );

    const box = vi.spyOn(screen.getByRole('button'), 'getBoundingClientRect');
    const placeAt = (top: number) => box.mockReturnValue(new DOMRect(0, top, 40, 40));

    placeAt(window.innerHeight + 200);
    await user.tab();
    placeAt(window.innerHeight + 100);
    fireEvent.scroll(document);
    placeAt(100);
    fireEvent.scroll(document);
    expect(screen.getByRole('tooltip')).toBeInTheDocument();

    placeAt(-80);
    fireEvent.scroll(document);
    expect(screen.queryByRole('tooltip')).not.toBeInTheDocument();
  });

  it('renders only the control when there is nothing to say', async () => {
    const user = userEvent.setup();
    render(
      <Tooltip content="">
        <button type="button">Guardar</button>
      </Tooltip>
    );

    await user.tab();
    expect(screen.queryByRole('tooltip')).not.toBeInTheDocument();
  });
});
