/**
 * Bookmark for any browser: sends the selected text, or else the page title.
 * The program finds the number in it, so the browser needs no rules (#86)
 */
export const wanted_bookmarklet =
  "javascript:(()=>{" +
  "const t=(String(getSelection()).trim()||document.title).replace(/\\s+/g,' ');" +
  "location.href='idam://want?text='+encodeURIComponent(t.slice(0,200))" +
  "})()";
