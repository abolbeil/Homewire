#!/usr/bin/env python3
"""Draws the signs that show which computer has keyboard and mouse.
Needs cairosvg and the font from app/assets/fonts installed."""
import cairosvg, os
here = os.path.dirname(os.path.abspath(__file__))
desk = '<rect x="4" y="8" width="56" height="37" rx="5"/><path d="M27 45V53H18V57H46V53H37V45Z"/>'
lap = '<rect x="11" y="11" width="42" height="30" rx="5"/><path d="M4 46H60L64 53H0Z"/>'
hints = {"chord": "Press Ctrl+Alt+Enter to switch", "right": "Press right Ctrl to switch", "scroll": "Press Scroll Lock to switch"}
for who, icon, title, bar in [("full", desk, "Controlling remote Windows", "#3FA35D"), ("desktop", desk, "Controlling remote Windows", "#3FA35D"), ("laptop", lap, "Controlling this laptop", "#F2C230")]:
    for h, t in hints.items():
        if who == "full":
            t = t.replace("to switch", "to leave full screen")
        if who == "laptop":
            t = t.replace("Press", "Click, or press")
        s = f'''<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 470 104"><rect x="1" y="1" width="468" height="102" rx="20" fill="#0F1C27" fill-opacity=".94" stroke="{bar}" stroke-width="2"/>
<g transform="translate(26 20)" fill="{bar}">{icon}</g>
<text x="112" y="50" font-family="Atkinson Hyperlegible Next" font-weight="700" font-size="25" fill="#fff">{title}</text>
<text x="112" y="77" font-family="Atkinson Hyperlegible Next" font-size="17" fill="#C3D1DB">{t}</text></svg>'''
        cairosvg.svg2png(bytestring=s.encode(), write_to=f"{here}/{who}-{h}.png", output_width=470, output_height=104)

s = f'''<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 560 104"><rect x="1" y="1" width="558" height="102" rx="20" fill="#0F1C27" fill-opacity=".94" stroke="#3FA35D" stroke-width="2"/>
<g transform="translate(26 20)" fill="#3FA35D">{desk}</g>
<text x="112" y="50" font-family="Atkinson Hyperlegible Next" font-weight="700" font-size="25" fill="#fff">Ctrl+Alt+End opens Task Manager</text>
<text x="112" y="77" font-family="Atkinson Hyperlegible Next" font-size="17" fill="#C3D1DB">On remote Windows. Ctrl+Alt+Del stays on this laptop.</text></svg>'''
cairosvg.svg2png(bytestring=s.encode(), write_to=f"{here}/ctrl-alt-del.png", output_width=560, output_height=104)

font = 'font-family="Atkinson Hyperlegible Next"'
for name, glyph, title in [("caps", "A", "Caps Lock"), ("num", "1", "Num Lock"), ("lock", "&#8597;", "Scroll Lock")]:
    for on in (True, False):
        c = "#3FA35D" if on else "#8397A5"
        key = f'<rect x="24" y="20" width="44" height="44" rx="9" fill="{c if on else "none"}" stroke="{c}" stroke-width="3"/>'
        g = f'<text x="46" y="51" text-anchor="middle" {font} font-weight="700" font-size="25" fill="{"#fff" if on else c}">{glyph}</text>'
        if name == "lock":
            g = f'<path d="M46 28V56M39 35L46 28L53 35M39 49L46 56L53 49" fill="none" stroke="{"#fff" if on else c}" stroke-width="3.500" stroke-linecap="round" stroke-linejoin="round"/>'
        s = f'''<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 280 84"><rect x="1" y="1" width="278" height="82" rx="18" fill="#0F1C27" fill-opacity=".94" stroke="{c}" stroke-width="2"/>{key}{g}
<text x="88" y="51" {font} font-weight="700" font-size="23" fill="#fff">{title} {"on" if on else "off"}</text></svg>'''
        cairosvg.svg2png(bytestring=s.encode(), write_to=f"{here}/{name}-{'on' if on else 'off'}.png", output_width=280, output_height=84)
