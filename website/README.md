# Glee website

A single-page site for Glee. It is plain HTML, CSS and JavaScript: no build
step, no packages, no external fonts or scripts, and no tracking.

## Preview

```sh
python3 -m http.server 8000 --directory website
```

Then open <http://127.0.0.1:8000>.

## Before publishing

Open `config.js` and set `repo` to the GitHub repository that hosts Glee's
releases, for example `"your-account/glee"`. The Download buttons then open the
latest release (and show the right label for Windows or macOS), and the footer
links to the source code, releases and privacy policy. Until it is set, the
buttons scroll to the download section.

## Files

| File | What it is |
| --- | --- |
| `index.html` | The page and all of its text |
| `styles.css` | Layout, colors and responsive rules (Glee brand colors) |
| `site.js` | Download links, header shadow, scroll reveal |
| `config.js` | The one setting to edit (see above) |
| `assets/brand/` | Logo and icons from `brand/assets/` |
| `assets/screens/` | Screenshots of Glee's real interface |

## Screenshots

The screenshots show Glee's actual interface with sample characters and
conversations. To refresh them after the app changes, run the app's front end
(`pnpm dev`) with sample data and capture each screen at 1180 x 860, then save
them as WebP into `assets/screens/`.

## Hosting

Any static host works: serve the `website` folder as the site root. For GitHub
Pages, use the **Publish website** workflow (Actions tab, Run workflow) after
turning on Pages in the repository settings and choosing "GitHub Actions" as
the source.
