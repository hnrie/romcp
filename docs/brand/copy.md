# romcp copy kit

Use the [brand guide](README.md) for artwork and the [project README](../../README.md) for setup. The descriptions below are ready to reuse. For the templates, replace the bracketed details before posting.

## Repository and directory listings

**Tagline**

> Roblox docs in your MCP workflow.

**GitHub About**

> Read-only Rust MCP server for Roblox Creator Docs and the community Roblox API Reference. Look up APIs and guides without opening Studio.

**Directory entry**

> romcp brings Roblox documentation into a Model Context Protocol (MCP) client. Look up a method such as `TweenService:Create`, find a Creator Docs guide, or inspect a class in the community Roblox API Reference. It reads documentation; it doesn’t edit places or run Luau.

**Independence line** · Use next to a listing or publication that might be mistaken for a Roblox property.

> romcp is an independent project. It is not affiliated with or endorsed by Roblox.

## First lookup

Use this as the first prompt in a quickstart after the reader has connected the server:

> Use romcp to look up TweenService:Create and show its parameters.

For a tool-level example, use `roblox_lookup` with `{"symbol":"TweenService:Create"}`. This is a documentation lookup, not an invocation of the Roblox method.

## Social post

> What parameters does `TweenService:Create` take? Ask romcp from your MCP client. It reads Roblox Creator Docs and the community API Reference, so you can check the signature without opening Studio. Setup: https://github.com/hnrie/romcp

## Release note

Use the **released tag and its actual assets**, not the version in Cargo.toml or an unreleased change on the default branch. Delete any inapplicable lines.

```text
romcp [tag]: [one concrete change]

[What a reader can do now, or what used to go wrong and how it behaves in this release.]
Try it: [one exact prompt or command supported by this build].
Upgrade note: [changed setting, compatibility limit, or action the reader needs to take].
Verified on: [specific OS, client or transport actually tested].
Release and downloads: [URL for this tag].
```

For a change limited to the artwork, keep the note equally narrow:

> The brand kit adds an open-book mark, square avatars, and a social preview for romcp. Look for the assets in `docs/brand/`.

## Maintainer outreach

**Subject:** romcp for [directory or resource list]

> Hi [name], would romcp fit the [specific section] in [directory]? It’s a read-only Rust MCP server for Roblox documentation. For example, a developer can look up `TweenService:Create` from an MCP client without opening Studio.
>
> The [project README](https://github.com/hnrie/romcp) has setup instructions. Suggested listing: “Look up Roblox Creator Docs and the community Roblox API Reference from an MCP client.”

These are drafts, not announcements of a listing or release.
