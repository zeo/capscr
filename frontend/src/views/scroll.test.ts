import { expect, it } from "vitest";
import { scrollToTop } from "./scroll";

// an element as ceri has it: a scroll offset that stays the same counts as not writable
function element(top: number) {
  return {
    get scrollTop() { return top; },
    set scrollTop(value: number) {
      if (value === top) throw new TypeError("property scrollTop is not writable");
      top = value;
    },
    scrollTo(to?: ScrollToOptions | number) {
      if (typeof to === "object") top = to.top ?? top;
    },
  };
}

it.each([0, 480])("goes to the top from %i without throwing", (top) => {
  const scroller = element(top);
  scrollToTop(scroller);
  expect(scroller.scrollTop).toBe(0);
});
