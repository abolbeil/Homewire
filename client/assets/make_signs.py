#!/usr/bin/env python3
"""Draws the signs that show which computer has keyboard and mouse.
Needs cairosvg and the font from app/assets/fonts installed."""
import cairosvg, os
here = os.path.dirname(os.path.abspath(__file__))
desk = '<rect x="4" y="8" width="56" height="37" rx="5"/><path d="M27 45V53H18V57H46V53H37V45Z"/>'
lap = '<rect x="11" y="11" width="42" height="30" rx="5"/><path d="M4 46H60L64 53H0Z"/>'
hints = {"chord": "Press Ctrl+Alt+Enter to switch", "right": "Press the right Ctrl key to switch", "scroll": "Press Scroll Lock to switch"}
for who, icon, title, bar in [("desktop", desk, "Controlling the desktop", "#3FA35D"), ("laptop", lap, "Controlling this laptop", "#F2C230")]:
    for h, t in hints.items():
        if who == "laptop":
            t = t.replace("Press", "Click, or press")
        s = f'''<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 440 104"><rect x="1" y="1" width="438" height="102" rx="20" fill="#0F1C27" fill-opacity=".94" stroke="{bar}" stroke-width="2"/>
<g transform="translate(26 20)" fill="{bar}">{icon}</g>
<text x="112" y="50" font-family="Atkinson Hyperlegible Next" font-weight="700" font-size="25" fill="#fff">{title}</text>
<text x="112" y="77" font-family="Atkinson Hyperlegible Next" font-size="17" fill="#C3D1DB">{t}</text></svg>'''
        cairosvg.svg2png(bytestring=s.encode(), write_to=f"{here}/{who}-{h}.png", output_width=440, output_height=104)
s = f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64"><rect x="1" y="1" width="62" height="62" rx="16" fill="#0F1C27" fill-opacity=".94" stroke="#F2C230" stroke-width="2"/><g transform="translate(12 13) scale(.62)" fill="#F2C230">{lap}</g></svg>'
cairosvg.svg2png(bytestring=s.encode(), write_to=f"{here}/badge.png", output_width=64, output_height=64)
