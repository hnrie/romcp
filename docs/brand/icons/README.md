# romcp interface icons

![Eight reference and server icons on light and dark backgrounds](specimen.svg)

| Asset | Use |
| --- | --- |
| [docs-search.svg](docs-search.svg) | Creator Docs search |
| [api-reference.svg](api-reference.svg) | Engine API classes, enums and members |
| [symbol-lookup.svg](symbol-lookup.svg) | Resolve a qualified symbol across sources |
| [resources.svg](resources.svg) | Readable MCP resources and URI templates |
| [transport.svg](transport.svg) | Network connections and MCP transports |
| [stdio.svg](stdio.svg) | Local client or terminal configuration |
| [cache-refresh.svg](cache-refresh.svg) | Refresh or revalidate cached data |
| [hierarchy.svg](hierarchy.svg) | Class inheritance and service trees |

**Sizing and color.** Each icon uses a 24 × 24 viewBox and a 1.75-unit round stroke. Use at 24 px when possible; 16 px is the smallest recommended size. These are transparent, monochrome SVGs. Inline an icon to inherit the surrounding CSS `color`; an SVG used via `<img>` does not inherit the parent’s color. Use ink (`#101827`) on paper (`#F5F7FA`), or mint (`#63F2C2`) on ink.

**Labels.** Beside visible text, use `aria-hidden="true"` on an inline icon or `alt=""` on an image. For an icon-only control, label the control with the action (for example, “Search docs”), not the shape.
