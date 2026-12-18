# Reference signal · design tokens

Set the reference in ink. Use the signal color for the part worth finding: a matched symbol, a selected index entry, or a link on a dark page. Keep the project name lowercase: **romcp**. Use exact case for API symbols such as `TweenService:Create`.

## Use the tokens

[tokens.css](tokens.css) is opt-in and sets no global styles. Add it to a document and set `data-romcp-theme="light"` or `"dark"` on the surface you own. The named CSS properties inherit within that surface. For renderers without CSS, [tokens.json](tokens.json) provides the same values: resolve `themes[theme][role]` to a name in `palette`. The dimensions and font stacks are CSS strings.

```html
<link rel="stylesheet" href="tokens.css">
<style>
  .reference {
    background: var(--romcp-canvas);
    color: var(--romcp-text);
    font: var(--romcp-size-body)/var(--romcp-leading-body) var(--romcp-sans);
    padding: var(--romcp-space-6);
  }
  .reference code { font-family: var(--romcp-mono); }
  .reference a { color: var(--romcp-link); text-decoration: underline; }
  .reference :focus-visible {
    outline: var(--romcp-focus-width) solid var(--romcp-focus);
    outline-offset: var(--romcp-focus-offset);
  }
</style>
<section class="reference" data-romcp-theme="light">
  <h2>Method reference</h2>
  <a href="https://create.roblox.com/docs/reference/engine/classes/TweenService#Create">
    <code>TweenService:Create</code>
  </a>
</section>
```

## Color and contrast

| Role | Light · on paper `#F5F7FA` | Dark · on ink `#101827` |
| --- | --- | --- |
| Reading text | Ink · 16.55:1 | Paper · 16.55:1 |
| Captions and metadata | Graphite `#526174` · 5.89:1 | Slate `#A9B6CA` · 8.66:1 |
| Links and offset focus outlines | Blue `#2459A2` · 6.47:1 | Mint `#63F2C2` · 12.70:1 |
| Essential lines and icons | Graphite · 5.89:1 | Slate · 8.66:1 |
| Highlighted reference | Ink **on mint** · 12.70:1 | Ink **on mint** · 12.70:1 |

Mint ink on paper is only 1.30:1. Use mint as a fill behind dark text, not as the sole visible boundary of a light-theme control. Slate on paper (1.91:1) and blue on ink (2.56:1) are also unsuitable for labels or meaningful lines. Underline text links; pair selected or status colors with an explicit label, check, or shape. For a mark beside the visible name, use empty alt text; for a standalone linked mark, give its link a destination name such as “romcp home”.

After editing either token file, run `python3 verify.py` in this folder. It compares the JSON and CSS and tests twelve role pairs using unrounded sRGB relative luminance ratios. Targets are **4.5:1** for normal text and **3:1** for meaningful non-text details against adjacent backgrounds. The table is rounded for display; it covers solid colors, not every use of an asset, focus treatment, or page. Recheck the actual background when compositing graphics. See W3C on [text contrast](https://www.w3.org/WAI/WCAG22/Understanding/contrast-minimum.html) and [non-text contrast](https://www.w3.org/WAI/WCAG22/Understanding/non-text-contrast.html).

## Type and spacing

| Role | Family / weight | Size / leading |
| --- | --- | --- |
| Display title | System sans / 700 | 2.5–4.5rem / 1.05 |
| Section heading | System sans / 600 | 1.5rem / 1.2 |
| Body copy | System sans / 400 | 1rem / 1.55 |
| Index label or file metadata | System mono / 400 | 0.8125rem / 1.4 |

Use monospace for exact identifiers, flags, and brief index labels, not paragraphs. Set paragraphs to about 64 characters per line. Space on a quarter-rem grid: 0.5rem between a label and its value, 1.5rem between entries, 3rem between sections. Use one crisp rule to separate sections rather than boxing every entry. At narrow widths or high zoom, wrap long identifiers or allow their code block to scroll without forcing the whole page sideways. No font downloads or build step are required.
