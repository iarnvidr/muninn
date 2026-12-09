/* Shared comment presentation for desktop Watch and the server PWA. */
(() => {
  'use strict';

  function el(tag, className, text) {
    const node = document.createElement(tag);
    node.className = className;
    if (text != null) node.textContent = text;
    return node;
  }

  function render(comment) {
    const article = el('article', 'comment');
    const header = el('header', 'comment-head');
    header.append(el('b', '', comment.author));
    if (comment.time) header.append(el('span', 'muted', comment.time));
    const body = el('p', 'comment-text', comment.text);
    article.append(header, body);

    const characters = Array.from(comment.text);
    if (characters.length > 280) {
      const preview = characters.slice(0, 250).join('').trimEnd() + '…';
      const toggle = el('button', 'link comment-toggle');
      toggle.type = 'button';
      let expanded = false;
      function update() {
        body.textContent = expanded ? comment.text : preview;
        toggle.textContent = expanded ? 'Show less' : 'Show more';
        toggle.setAttribute('aria-expanded', String(expanded));
      }
      toggle.addEventListener('click', () => { expanded = !expanded; update(); });
      update();
      article.append(toggle);
    }

    if (comment.likes !== '') {
      article.append(el('footer', 'comment-foot muted', comment.likes + (comment.likes === '1' ? ' like' : ' likes')));
    }
    return article;
  }

  window.MuninnComments = { render };
})();
