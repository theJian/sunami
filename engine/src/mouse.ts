import type { WebContents } from "electron";
import type { MouseEvent } from "./protocol";

type Button = NonNullable<Electron.MouseInputEvent["button"]>;
const MULTI_CLICK_MS = 500;
const CLICK_SLOP = 4;

export class PageMouse {
  private position?: { x: number; y: number };
  private click?: { button: Button; x: number; y: number; time: number; count: number };
  private pressed = new Map<Button, number>();

  constructor(private readonly contents: WebContents) {}

  send(event: MouseEvent, modifiers: NonNullable<Electron.InputEvent["modifiers"]>): void {
    const { x_px: x, y_px: y, kind, button } = event;
    const previous = this.position;
    this.position = { x, y };

    if (kind === "wheel") {
      this.click = undefined;
      this.contents.sendInputEvent({
        type: "mouseWheel", x, y, modifiers,
        deltaX: event.delta_x, deltaY: event.delta_y,
        wheelTicksX: Math.sign(event.delta_x), wheelTicksY: Math.sign(event.delta_y),
        hasPreciseScrollingDeltas: false, canScroll: true,
      });
      return;
    }

    const last = this.click;
    if (last && (Math.abs(x - last.x) > CLICK_SLOP || Math.abs(y - last.y) > CLICK_SLOP)) {
      this.click = undefined;
    }
    const primary = button === "left" || button === "middle" || button === "right" ? button : undefined;
    let clickCount = 0;
    if (primary && kind === "down") {
      const time = performance.now();
      clickCount = primary === "left" && this.click?.button === primary && time - this.click.time <= MULTI_CLICK_MS
        ? this.click.count % 3 + 1
        : 1;
      this.click = { button: primary, x, y, time, count: clickCount };
      this.pressed.set(primary, clickCount);
    } else if (primary && kind === "up") {
      clickCount = this.pressed.get(primary) ?? 1;
      this.pressed.delete(primary);
    }
    for (const held of this.pressed.keys()) modifiers.push(`${held}buttondown`);
    this.contents.sendInputEvent({
      type: kind === "down" ? "mouseDown" : kind === "up" ? "mouseUp" : "mouseMove",
      x, y, button: primary, clickCount, modifiers,
      movementX: previous ? x - previous.x : 0,
      movementY: previous ? y - previous.y : 0,
    });
  }

  refreshHover(): void {
    if (!this.position || this.pressed.size > 0) return;
    this.contents.sendInputEvent({ type: "mouseMove", ...this.position });
  }

  leave(): void {
    // Release outside the page so losing capture cannot activate a link under the last position.
    for (const [button, clickCount] of this.pressed) {
      this.contents.sendInputEvent({ type: "mouseUp", button, x: -1, y: -1, clickCount });
    }
    this.pressed.clear();
    this.contents.sendInputEvent({ type: "mouseLeave", x: -1, y: -1 });
    this.position = undefined;
    this.click = undefined;
  }
}
