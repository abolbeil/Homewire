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
