'use strict';

const assert = require('node:assert/strict');

const LIGHT_BACKGROUND = 'rgb(238, 241, 238)';
const DARK_BACKGROUND = 'rgb(18, 22, 20)';

async function readSession(page) {
  return page.evaluate(async () => {
    const response = await fetch('/api/session', { cache: 'no-store' });
    if (!response.ok) throw new Error(`session status ${response.status}`);
    return response.json();
  });
}

async function readThemeState(page) {
  return page.evaluate(() => {
    const root = document.documentElement;
    const pressed = [...document.querySelectorAll('[data-theme-choice]')]
      .filter(button => button.getAttribute('aria-pressed') === 'true')
      .map(button => button.dataset.themeChoice);
    return {
      attribute: root.getAttribute('data-theme'),
      colorScheme: getComputedStyle(root).colorScheme,
      background: getComputedStyle(document.body).backgroundColor,
      pressed,
      localCache: localStorage.getItem('thendock-theme')
    };
  });
}

async function waitForTheme(page, choice, background) {
  await page.waitForFunction(({ expectedChoice, expectedBackground }) => {
    const root = document.documentElement;
    const expectedAttribute = expectedChoice === 'system' ? null : expectedChoice;
    const pressed = [...document.querySelectorAll('[data-theme-choice]')]
      .filter(button => button.getAttribute('aria-pressed') === 'true')
      .map(button => button.dataset.themeChoice);
    return root.getAttribute('data-theme') === expectedAttribute &&
      pressed.length === 1 &&
      pressed[0] === expectedChoice &&
      getComputedStyle(document.body).backgroundColor === expectedBackground;
  }, { expectedChoice: choice, expectedBackground: background });
  return readThemeState(page);
}

async function selectTheme(page, choice, background) {
  const responsePromise = page.waitForResponse(response => {
    try {
      return new URL(response.url()).pathname === '/api/theme' &&
        response.request().method() === 'POST';
    } catch {
      return false;
    }
  });
  await page.click(`[data-theme-choice="${choice}"]`);
  const response = await responsePromise;
  assert.equal(response.status(), 200, `theme ${choice} response status`);
  const body = await response.json();
  assert.equal(body.theme, choice);
  return waitForTheme(page, choice, background);
}

module.exports = {
  DARK_BACKGROUND,
  LIGHT_BACKGROUND,
  readSession,
  readThemeState,
  selectTheme,
  waitForTheme
};
