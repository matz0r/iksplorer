"""Writes the soft flat file icons, in the style of the folders: no dark
outlines; one page shape per icon whose own fill and markings say the type,
clipped to the page, with light falling from the top, a darker folded corner
with a soft shadow, and a faint edge so pale pages stand out on white."""
import os, sys
# Run from the project folder: python3 assets/make_file_icons.py
out = sys.argv[1] if len(sys.argv) > 1 else os.path.join(os.path.dirname(__file__), "icons", "files")
PAGE = 'M6.5 3h8L19 7.5v12a1.5 1.5 0 0 1-1.5 1.5h-11A1.5 1.5 0 0 1 5 19.5v-15A1.5 1.5 0 0 1 6.5 3z'
FOLD = 'M14.5 3v3a1.5 1.5 0 0 0 1.5 1.5h3z'
# The fold's shadow on the page, below and left of it.
FOLD_SHADOW = 'M14.5 3v3.4a1.6 1.6 0 0 0 1.6 1.6H19v.6h-3.2a2 2 0 0 1-2-2V3z'

def icon(name, top, bottom, fold, edge, inside=''):
    return f'''<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" stroke-linecap="round" stroke-linejoin="round">
  <!-- {name}: soft flat like the folders; written by assets/make_file_icons.py -->
  <defs>
    <clipPath id="page"><path d="{PAGE}"/></clipPath>
    <linearGradient id="fill" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="{top}"/><stop offset="1" stop-color="{bottom}"/></linearGradient>
    <linearGradient id="light" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#fff" stop-opacity=".28"/><stop offset=".5" stop-color="#fff" stop-opacity="0"/></linearGradient>
  </defs>
  <path fill="url(#fill)" d="{PAGE}"/>
  <g clip-path="url(#page)">
{inside}    <path fill="url(#light)" d="M0 0h24v24H0z"/>
    <path fill="#000" opacity=".12" d="{FOLD_SHADOW}"/>
  </g>
  <path fill="none" stroke="{edge}" stroke-width=".8" d="{PAGE}"/>
  <path fill="{fold}" d="{FOLD}"/>
</svg>
'''

# Paper: white to warm grey, the edge a little darker so it shows on white.
PAPER = ('#ffffff', '#efe9dd', '#d9cfba', '#b3a68d')
icons = {
    'file': (*PAPER, ''),
    'text': (*PAPER,
        '    <path fill="none" stroke="#968d7e" stroke-width="1.4" d="M8 11h8M8 14h8M8 17h5"/>\n'),
    'document': (*PAPER,
        '    <path fill="none" stroke="#2f6fd6" stroke-width="1.8" d="M8 10h4"/>\n'
        '    <path fill="none" stroke="#6a9be6" stroke-width="1.4" d="M8 13h8M8 15.5h8M8 18h6"/>\n'),
    'code': (*PAPER,
        '    <path fill="none" stroke="#14998c" stroke-width="1.8" d="M9.5 11.5 7.5 14l2 2.5M14.5 11.5l2 2.5-2 2.5M12.8 10.8l-1.6 6.4"/>\n'),
    # The lower part of the page is red.
    'pdf': (*PAPER,
        '    <path fill="#e5463b" d="M0 13h24v12H0z"/>\n'
        '    <path fill="#000" opacity=".12" d="M0 13h24v.8H0z"/>\n'
        '    <path fill="none" stroke="#fff" stroke-width="1.4" d="M8 16.2h8M8 18.6h5"/>\n'
        '    <path fill="none" stroke="#e5463b" stroke-width="1.6" d="M8 9h5"/>\n'),
    # The page is the sheet: green, ruled into cells.
    'spreadsheet': ('#5cc775', '#3aa957', '#2c8a45', '#2f8f48',
        '    <path fill="#000" opacity=".1" d="M0 0h24v10H0z"/>\n'
        '    <path fill="none" stroke="#e9f8ec" stroke-width="1" d="M0 10h24M0 13.6h24M0 17.2h24M9.6 10v12M14.4 10v12"/>\n'),
    # The page is the slide: orange with a bar chart.
    'presentation': ('#f9ab55', '#ef8a24', '#c4680f', '#d07418',
        '    <path fill="#fff" d="M8 18v-3h2v3zM11 18v-6h2v6zM14 18v-4.5h2V18z"/>\n'
        '    <path fill="none" stroke="#fff" stroke-width="1.2" d="M7.5 9.5h5"/>\n'),
    # The page is the picture: sky, sun and hills to its edges.
    'image': ('#a9dcf7', '#6fbbe6', '#4c9acb', '#5aa3cf',
        '    <circle cx="10" cy="9.5" r="2" fill="#ffd25a"/>\n'
        '    <path fill="#3f9e4d" d="M3 22v-5l5-4.5 4 3.5 3-2.5 6 5V22z"/>\n'
        '    <path fill="#5cbd69" d="M3 22v-3.5l5-4 4 3.4 3-2.4 6 4.8V22z"/>\n'),
    # The page is the screen: purple with a play button, film holes at the side.
    'video': ('#ab80ea', '#8a5bd6', '#6a3fae', '#7148b8',
        '    <path fill="#fff" stroke="#fff" stroke-width="1.2" d="M10 10.8v5.4l4.6-2.7z"/>\n'
        '    <path fill="none" stroke="#6a3fae" stroke-width="1.4" d="M7 6.5v0M7 9.5v0M7 12.5v0M7 15.5v0M7 18.5v0"/>\n'),
    'audio': ('#f590b6', '#ea6797', '#c4467a', '#cc4f82',
        '    <path fill="none" stroke="#fff" stroke-width="1.6" d="M11 17V10.5l4.5-1.2v6"/>\n'
        '    <ellipse cx="9.6" cy="17.2" rx="1.8" ry="1.4" fill="#fff"/>\n'
        '    <ellipse cx="14.1" cy="15.6" rx="1.8" ry="1.4" fill="#fff"/>\n'),
    # The page is a yellow pouch, zipped down the middle, in the folders' colours.
    'archive': ('#ffd76e', '#f6b02e', '#d2851a', '#d99a2a',
        '    <path fill="none" stroke="#9a5a00" stroke-width="1.2" d="M11 3.5h1.2M12.8 5.5H14M11 7.5h1.2M12.8 9.5H14"/>\n'
        '    <rect x="10.4" y="11" width="3.2" height="5" rx="1" fill="#fffaf0"/>\n'
        '    <path fill="none" stroke="#9a5a00" stroke-width="1" d="M11.4 14.6h1.2"/>\n'),
}
for name, (top, bottom, fold, edge, inside) in icons.items():
    with open(os.path.join(out, name + '.svg'), 'w') as f:
        f.write(icon(name, top, bottom, fold, edge, inside))
