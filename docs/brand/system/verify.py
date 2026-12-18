"""Check token parity and WCAG solid sRGB color pairs. Python 3, standard library."""
import json
import re
from pathlib import Path

ROOT = Path(__file__).resolve().parent
TOKENS = json.loads((ROOT / "tokens.json").read_text(encoding="utf-8"))
CSS = (ROOT / "tokens.css").read_text(encoding="utf-8")


def css_tokens(selector):
    block = re.search(re.escape(selector) + r"\s*\{([^}]+)\}", CSS)
    if not block:
        raise ValueError(f"Missing CSS selector: {selector}")
    return dict(re.findall(r"--romcp-([\w-]+)\s*:\s*([^;]+);", block[1]))


def check_css(selector, expected):
    if css_tokens(selector) != expected:
        raise ValueError(f"JSON and CSS disagree: {selector}")


def luminance(hex_rgb):
    def linear(channel):
        v = channel / 255
        return v / 12.92 if v <= 0.04045 else ((v + 0.055) / 1.055) ** 2.4
    rgb = [linear(int(hex_rgb[i:i + 2], 16)) for i in (1, 3, 5)]
    return sum(a * b for a, b in zip(rgb, (0.2126, 0.7152, 0.0722)))


def contrast(a, b):
    light, dark = sorted((luminance(a), luminance(b)), reverse=True)
    return (light + 0.05) / (dark + 0.05)


def main():
    palette = TOKENS["palette"]
    expected = {k: v for group in ("palette", "type", "layout")
                for k, v in TOKENS[group].items()}
    check_css("[data-romcp-theme]", expected)
    pairs = [
        ("text", "canvas", 4.5),
        ("muted", "canvas", 4.5),
        ("link", "canvas", 4.5),
        ("focus", "canvas", 3),
        ("keyline", "canvas", 3),
        ("on-highlight", "highlight", 4.5),
    ]
    for mode in ("light", "dark"):
        roles = TOKENS["themes"][mode]
        check_css(f'[data-romcp-theme="{mode}"]',
                  {k: f"var(--romcp-{v})" for k, v in roles.items()})
        for fg, bg, minimum in pairs:
            ratio = contrast(palette[roles[fg]], palette[roles[bg]])
            print(f"{mode:5} {fg:12} / {bg:9} {ratio:.2f}:1 (minimum {minimum}:1)")
            if ratio < minimum:
                raise ValueError("Contrast below target")
    for fg, bg in (("mint", "paper"), ("slate", "paper"), ("blue", "ink")):
        print(f"Avoid {fg} on {bg}: {contrast(palette[fg], palette[bg]):.2f}:1")


if __name__ == "__main__":
    main()
