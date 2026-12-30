(() => {
  // The version of this page, from its address: the bar may already be at the next one.
  const version = Number(location.pathname.split("/")[3]);
  const tell = message => parent.postMessage({ ottiri: 1, version, ...message }, "*");
  const send = text => { tell({ send: String(text) }); };
  // One answer of several. The bar collects them; the same question again replaces its answer,
  // an empty answer removes it. `of` is how many questions the page has, if it says so.
  const answer = (question, answer, of) => {
    tell({ question: String(question), answer: String(answer ?? ""), of: Number(of) || 0 });
  };
  Object.defineProperty(window, "ottiri", { value: Object.freeze({ send, answer }) });
  // A link to the web would replace the page. The bar offers to open it instead.
  addEventListener("click", event => {
    const link = event.target instanceof Element && event.target.closest("a[href]");
    if (!link || !/^https?:$/.test(link.protocol) || link.href.startsWith(new URL(".", document.baseURI).href)) return;
    event.preventDefault();
    tell({ open: link.href });
  });
})();
