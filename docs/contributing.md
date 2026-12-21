<div align="center">

# Contributing

**Help make Ars better for the people using it.**

[Home](../README.md) · [Report a problem](https://github.com/yaboirar/Ars/issues) · [Build from source](building.md)

</div>

---

## You don't need to write code

| You can help with | What to share |
| :--- | :--- |
| A bug | What you did, what you expected, and what happened |
| A naming mistake | Invented filenames that reproduce the problem and the names you wanted |
| A translation | The language, current wording, and a clearer alternative |
| An interface improvement | A screenshot or description of what is hard to use |
| Documentation | An unclear step, missing explanation, or broken link |

Start with an [issue](https://github.com/yaboirar/Ars/issues). For a larger change, explain the idea first so its purpose and scope are clear.

---

## Reporting a problem

Include your **Ars version**, **operating system**, and the shortest steps that reproduce it. On Linux, include your distribution and desktop. If Explorer is involved, say whether you opened Ars first or launched it from a right-click menu.

For filename problems, a before/expected table is useful:

| Original filename | Expected filename |
| :--- | :--- |
| `[Group] Ars - 19 [1080p].mkv` | `Ars S01E19.mkv` |

**Keep personal data out of reports.** Invented filenames usually suffice. Do not upload videos, private folder paths, settings, or undo history. Crop or blur personal details in screenshots.

---

## Making a change

1. Follow the [build guide](building.md) to set up the project.
2. Keep the change focused on one problem or improvement.
3. Test with disposable files or generated fixtures. Never use your only copy of a video.
4. Run the checks below and open a pull request explaining what changes for the user.

```powershell
cargo fmt --all --check
cargo clippy --workspace --locked --all-targets -- -D warnings
cargo test --workspace --locked
```

Add a regression test when fixing behavior that could break again, such as episode detection, Explorer selections, media parsing, or undo. In the pull request, describe the problem, the resulting behavior, and how you checked it.

On Linux, use `-p ars` instead of `--workspace`; the other workspace members provide Windows integration.

### Interface changes

Include before/after screenshots at normal and minimum window sizes. Check keyboard selection, resizing, window dragging, and translated text. An idle window should stay idle after animations finish.

### Documentation changes

Use everyday language in user-facing pages. Keep the README's existing visual structure, screenshots, and download links; make focused adjustments rather than replacing the page. Put build commands and implementation details in the developer guides.

---

## Licenses and assets

Code contributions use the project's [MIT license](../LICENSE). Only add artwork, fonts, or dependencies with clear redistribution terms, and include the required notices.

The supplied Ars logo is outside the code license. Read [third-party notices](licenses/third-party-notices.md) before reusing or changing project assets.
