# romcp brand kit

**Roblox docs in your MCP workflow.**

[<img src="preview.png" width="660" alt="romcp identity sheet: the open-book mark with its signal dot, lowercase wordmark on light and dark, color palette, and eight interface icons.">](preview.png)

The book stands for the reference; the dot marks the thing you came to find. That idea, **Reference signal**, is also the rule for making a graphic: give one useful detail the accent, such as the symbol in an otherwise quiet line of documentation.

## Choose an asset

| Where it goes | Files | How to use it |
| --- | --- | --- |
| Project header or partner listing | Wordmark [on light](marks/wordmark-on-light.svg) · [on dark](marks/wordmark-on-dark.svg) | Use the supplied horizontal artwork for a first introduction. The filename describes the **background**. |
| Small signature on a known background | Transparent glyph [on light](marks/glyph-on-light.svg) · [on dark](marks/glyph-on-dark.svg); single-color [on light](marks/mono-on-light.svg) · [on dark](marks/mono-on-dark.svg) | Use the glyph when the name is already present; use monochrome when only one ink is available. |
| Avatar or directory thumbnail | [Square SVG](marks/icon.svg) · [512 px PNG](exports/romcp-avatar-512.png) · [128 px PNG](exports/romcp-avatar-128.png) | Use the dark tile without added lettering. Choose the larger PNG for upload and leave room for the platform’s crop. |
| Web favicon or touch shortcut | [Multi-size ICO](exports/romcp-favicon.ico) · [180 px touch icon](exports/romcp-apple-touch-180.png) | The ICO contains 16, 32 and 48 px images. Have the site reference the ICO and the opaque PNG as its favicon and Apple touch icon respectively. |
| README | [Banner SVG](social/readme-banner.svg) | Use the 1000 × 288 banner at its native aspect ratio; keep the project description and quickstart as selectable text beneath it. |
| GitHub repository social preview | [Upload PNG](social/github-social.png) · [Editable SVG](social/github-social.svg) | Use the 1280 × 640 PNG for the repository’s social preview. Suggested alt: “romcp: Roblox docs in your MCP workflow.” |
| Release announcement | [Editable release card](social/release-card.svg) · [Release note template](copy.md#release-note) | On a copy of the 1280 × 640 SVG, replace the tag, headline and destination. Export to PNG and preview at feed size. Put the same news and a clickable release link in the post. |
| Tool diagrams and documentation | [Eight SVG icons](icons/README.md) · [All icons at a glance](icons/specimen.svg) | Use the 24 px line icons for functions such as symbol lookup and stdio. They are not alternate project logos. |
| Web and print materials | [Design system](system/README.md) · [CSS](system/tokens.css) · [JSON](system/tokens.json) · [Copy kit](copy.md) | Reuse the palette, type scale and voice; print with the single-color mark when a second ink isn’t available. |

The avatar, favicon, touch icon and social preview are **files ready to use**, not live account or site settings. They do not add a desktop app, tray icon or published GitHub metadata.

## Place the mark

- Keep the name lowercase, including at the start of a sentence: **romcp**. For the executable, use code formatting: `romcp`. Leave Roblox, Rust, MCP, Luau and API symbol casing unchanged.
- Give the mark space. As a starting point, leave **one quarter of the icon height** free on each side of a stand-alone mark or wordmark. At a 32 px icon height that is an 8 px margin. Built-in padding is intentional; don’t trim it off to make an avatar fill its tile.
- For small spaces, switch to the square glyph instead of shrinking the wordmark. Prefer 32 px or larger for the glyph; use the supplied ICO for a 16 px browser tab. Keep the full wordmark at least 120 px wide.
- Preserve the geometry: the line separating from the page and the gap before the dot are part of the mark. Don’t add a glow, rotate the book, replace the dot with a status indicator, or combine it with the Roblox logo.
- When the mark sits next to the visible name, it can be decorative (`alt=""`). If it is the only content of a link, name the destination, for example “romcp on GitHub”. A diagram icon needs a text label whenever its meaning isn’t otherwise clear.

## Color, type and layout

| Color | Use |
| --- | --- |
| Ink `#101827` and paper `#F5F7FA` | Default text and canvas, reversed for dark mode. |
| Mint `#63F2C2` | Signal dot, link or focus indicator on ink. On paper, use it as a highlight **behind ink text**, not as text. |
| Blue `#2459A2` | Light-theme link, focus indicator and signal dot on paper. |
| Slate `#A9B6CA` and graphite `#526174` | Secondary text: slate on ink; graphite on paper. |

In a reference card, set the question in system sans and the exact symbol in system mono. Keep the method punctuation: `TweenService:Create`, not “Tween Service Create.” One rule can separate a label from its result; a different border around every line competes with the thing being looked up. Underline text links and don’t use color alone to distinguish a result from a warning. The [design tokens and contrast table](system/README.md) include precise pairings, sizes and spacing.

## Write like a reference

Address a developer who wants an answer, not a product pitch. Start with what they can look up. Name the source when it matters: [Roblox Creator Docs](https://create.roblox.com/docs) are official; the [Roblox API Reference](https://robloxapi.github.io/ref/) is community-maintained. **romcp is independent and is not affiliated with or endorsed by Roblox.**

| Instead of | Write |
| --- | --- |
| “Unlock the power of Roblox AI.” | “Look up the parameters of `TweenService:Create` from your MCP client.” |
| “Connect to your Studio project.” | “Connect your MCP client to romcp to read documentation.” |
| “Works offline.” | “You can list the tools without fetching docs. Retrieving documentation needs outbound HTTPS.” |

Use the [copy kit](copy.md) for listings, a first lookup, social posts and outreach. Use the [project README](../../README.md) for actual setup and capabilities. A source change, a passing test and a published binary are different claims; a release card should describe only the named release.
