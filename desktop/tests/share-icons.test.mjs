import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import test from 'node:test';
import vm from 'node:vm';

const source = await readFile(new URL('../ui/share-image.js', import.meta.url), 'utf8');
const context = vm.createContext({
  el: (tag, props, children) => ({ tag, ...props, children }),
  card: (title, color, body) => body,
  fixed1: String, grouped: String,
  window: { Splat3Records: { imageSrc: (url) => url === enemyUrl ? cachedEnemyUrl : null } },
});
const enemyUrl = 'https://api.lp1.av5ja.srv.nintendo.net/resources/prod/v3/coop_enemy_img/steelhead.png?example=expired';
const cachedEnemyUrl = `splat3img://localhost/v3/coop_enemy_img/steelhead.png?src=${encodeURIComponent(enemyUrl)}`;
vm.runInContext(`${source.slice(source.indexOf('  function grade('), source.indexOf('  function buildShare('))}\nthis.render = contribution; this.renderGrade = grade;`, context);

test('share enemy icons use the desktop image cache so they can be embedded in the PNG', () => {
  const body = context.renderGrade({ enemies: [{ name: '炸弹鱼', count: 3, image: enemyUrl }] }, 'month');
  const [icon, count] = body.children[1].children[0].children;
  assert.equal(icon.src, cachedEnemyUrl);
  assert.equal(count.text, '×3');
});

test('share enemy names are shown when there is no usable image URL', () => {
  for (const image of [null, 'https://example.com/image.png']) {
    const body = context.renderGrade({ enemies: [{ name: '炸弹鱼', count: 3, image }] }, 'season');
    const [label] = body.children[1].children[0].children;
    assert.equal(label.tag, 'span');
    assert.equal(label.text, '炸弹鱼');
  }
});

test('share rescue icons select light variants for both species and retain dark originals', () => {
  for (const [species, asset] of [['OCTOLING', 'octo'], ['INKLING', 'squid'], [null, 'squid']]) {
    for (const look of ['light', 'dark']) {
      const body = context.render({}, species, look);
      const suffix = look === 'light' ? '-light' : '';
      assert.equal(body.children[2].children[0].src, `images/helpen-${asset}${suffix}.svg`);
      assert.equal(body.children[3].children[0].src, `images/helped-${asset}${suffix}.svg`);
      assert.equal(body.children[0].children[0].src, 'images/gold-ikura.svg');
    }
  }
});

test('light rescue assets change only white fills and preserve geometry and other colors', async () => {
  for (const kind of ['helpen', 'helped']) {
    for (const species of ['squid', 'octo']) {
      const original = await readFile(new URL(`../ui/images/${kind}-${species}.svg`, import.meta.url), 'utf8');
      const light = await readFile(new URL(`../ui/images/${kind}-${species}-light.svg`, import.meta.url), 'utf8');
      assert.notEqual(light, original);
      assert.equal(light, original.replace(/fill="(?:white|#fff|#ffffff)"/gi, 'fill="#44424f"'));
    }
  }
});
