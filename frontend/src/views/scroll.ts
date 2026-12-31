// setting scrollTop or scrollLeft to the value it has throws in ceri, and an effect that throws
// takes the effects after it along. scrollTo and scrollBy take any value
export const scrollToTop = (scroller: Pick<Element, "scrollTo"> | null | undefined) => scroller?.scrollTo({ top: 0 });
