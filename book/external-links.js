// Open links that leave the documentation site in a new window.
// Wired in through `additional-js` in book.toml; kept outside book/src,
// which the release package restricts to Markdown.
(function () {
  "use strict";
  function openExternalLinksInNewWindow() {
    var links = document.querySelectorAll("a[href]");
    for (var i = 0; i < links.length; i++) {
      var link = links[i];
      var url;
      try {
        url = new URL(link.getAttribute("href"), document.baseURI);
      } catch (error) {
        continue;
      }
      if ((url.protocol !== "http:" && url.protocol !== "https:") || url.origin === window.location.origin) {
        continue;
      }
      link.target = "_blank";
      link.rel = "noopener noreferrer";
    }
  }
  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", openExternalLinksInNewWindow);
  } else {
    openExternalLinksInNewWindow();
  }
})();
