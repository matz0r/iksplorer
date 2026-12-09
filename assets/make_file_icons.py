"""Writes the comic-style file icons: one page shape per icon; the page's own
fill and markings say the type, clipped to the page, outlined once on top."""
import os, sys
# Run from the project folder: python3 assets/make_file_icons.py
out = sys.argv[1] if len(sys.argv) > 1 else os.path.join(os.path.dirname(__file__), "icons", "files")
O = '#5c3d06'  # outline, as the folders
PAGE = 'M6.5 3h8L19 7.5v12a1.5 1.5 0 0 1-1.5 1.5h-11A1.5 1.5 0 0 1 5 19.5v-15A1.5 1.5 0 0 1 6.5 3z'
FOLD = 'M14.5 3v3a1.5 1.5 0 0 0 1.5 1.5h3'

def icon(name, fill, fold, inside=''):
    return f'''<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" stroke-linecap="round" stroke-linejoin="round">
  <!-- {name}: comic style like the folders; written by assets/make_file_icons.py -->
  <defs><clipPath id="page"><path d="{PAGE}"/></clipPath></defs>
  <path fill="{fill}" d="{PAGE}"/>
  <g clip-path="url(#page)">
{inside}  </g>
  <path fill="{fold}" stroke="{O}" stroke-width="1.5" d="{FOLD}"/>
  <path fill="none" stroke="{O}" stroke-width="1.5" d="{PAGE}"/>
</svg>
'''

PAPER, PAPER_FOLD = '#fffdf6', '#e9dfc6'
icons = {
    'file': (PAPER, PAPER_FOLD, ''),
    'text': (PAPER, PAPER_FOLD,
        '    <path fill="none" stroke="#8b8478" stroke-width="1.5" d="M8 11h8M8 14h8M8 17h5"/>\n'),
    'document': (PAPER, PAPER_FOLD,
        '    <path fill="none" stroke="#2f6fd6" stroke-width="1.8" d="M8 10h4"/>\n'
        '    <path fill="none" stroke="#2f6fd6" stroke-width="1.5" d="M8 13h8M8 15.5h8M8 18h6"/>\n'),
    'code': (PAPER, PAPER_FOLD,
        '    <path fill="none" stroke="#14998c" stroke-width="1.8" d="M9.5 11.5 7.5 14l2 2.5M14.5 11.5l2 2.5-2 2.5M12.8 10.8l-1.6 6.4"/>\n'),
    # The lower part of the page is red.
    'pdf': (PAPER, PAPER_FOLD,
        '    <path fill="#e5463b" d="M0 13h24v12H0z"/>\n'
        '    <path fill="none" stroke="#5c3d06" stroke-width="1.2" d="M4 13h16"/>\n'
        '    <path fill="none" stroke="#fff" stroke-width="1.4" d="M8 16h8M8 18.5h5"/>\n'
        '    <path fill="none" stroke="#e5463b" stroke-width="1.5" d="M8 9h5"/>\n'),
    # The page is the sheet: green, ruled into cells.
    'spreadsheet': ('#4cbb66', '#2f8f48',
        '    <path fill="#3a9e52" d="M0 0h24v10H0z"/>\n'
        '    <path fill="none" stroke="#e9f8ec" stroke-width="1.1" d="M0 10h24M0 13.6h24M0 17.2h24M9.6 10v12M14.4 10v12"/>\n'),
    # The page is the slide: orange with a bar chart.
    'presentation': ('#f59a3c', '#c96e17',
        '    <path fill="#fff" d="M8 18v-3h2v3zM11 18v-6h2v6zM14 18v-4.5h2V18z"/>\n'
        '    <path fill="none" stroke="#fff" stroke-width="1.2" d="M7.5 9.5h5"/>\n'),
    # The page is the picture: sky, sun and hills to its edges.
    'image': ('#8fd0f4', '#5aa9d6',
        '    <circle cx="10" cy="9.5" r="2" fill="#ffcc3d" stroke="#5c3d06" stroke-width="1.2"/>\n'
        '    <path fill="#4fb35c" stroke="#5c3d06" stroke-width="1.2" d="M3 22v-5l5-4.5 4 3.5 3-2.5 6 5V22z"/>\n'),
    # The page is the screen: purple with a play button, film holes at the side.
    'video': ('#9b6be0', '#6f43b3',
        '    <path fill="#fff" stroke="#fff" stroke-width="1.2" d="M10 10.8v5.4l4.6-2.7z"/>\n'
        '    <path fill="none" stroke="#6f43b3" stroke-width="1.4" d="M7 6.5v0M7 9.5v0M7 12.5v0M7 15.5v0M7 18.5v0"/>\n'),
    'audio': ('#f07aa6', '#c94d7d',
        '    <path fill="none" stroke="#fff" stroke-width="1.6" d="M11 17V10.5l4.5-1.2v6"/>\n'
        '    <ellipse cx="9.6" cy="17.2" rx="1.8" ry="1.4" fill="#fff"/>\n'
        '    <ellipse cx="14.1" cy="15.6" rx="1.8" ry="1.4" fill="#fff"/>\n'),
    # The page is a yellow pouch, zipped down the middle.
    'archive': ('#f6c64a', '#c99a1e',
        '    <path fill="none" stroke="#5c3d06" stroke-width="1.3" d="M11 3.5h1.2M12.8 5.5H14M11 7.5h1.2M12.8 9.5H14"/>\n'
        '    <rect x="10.4" y="11" width="3.2" height="5" rx="1" fill="#fffdf6" stroke="#5c3d06" stroke-width="1.2"/>\n'),
}
for name, (fill, fold, inside) in icons.items():
    with open(os.path.join(out, name + '.svg'), 'w') as f:
        f.write(icon(name, fill, fold, inside))
