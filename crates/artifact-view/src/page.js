(() => {
  const tell = message => parent.postMessage({ ottiri: 1, ...message }, "*");
  const send = text => { tell({ send: String(text) }); };
  Object.defineProperty(window, "ottiri", { value: Object.freeze({ send }) });
  // A link to the web would replace the page. The bar offers to open it instead.
  addEventListener("click", event => {
    const link = event.target instanceof Element && event.target.closest("a[href]");
    if (!link || !/^https?:$/.test(link.protocol) || link.href.startsWith(new URL(".", document.baseURI).href)) return;
    event.preventDefault();
    tell({ open: link.href });
  });
})();
