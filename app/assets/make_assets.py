#!/usr/bin/env python3
"""Draws the house scene (day, night), the icons and the app icons."""
import os, struct, subprocess, sys
here = os.path.dirname(os.path.abspath(__file__))
def w(p, s): open(os.path.join(here, p), "w").write(s)

def scene(c):
    lit = c["lamp"]
    return f'''<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 880 260">
<path d="M0 226H880" stroke="{c['line']}" stroke-width="3"/>
<path d="M22 72L440 6L858 72" fill="none" stroke="{c['roof']}" stroke-width="12" stroke-linecap="round" stroke-linejoin="round"/>
<path d="M690 44V14H724V50Z" fill="{c['roof']}"/>
<path d="M48 74L440 13L832 74V226H48Z" fill="{c['wall']}"/>
<path d="M54 80H432V220H54Z" fill="{c['rooma']}"/><path d="M448 80H826V220H448Z" fill="{c['roomb']}"/>
<path d="M54 212H432V220H54ZM448 212H826V220H448Z" fill="{c['skirt']}"/>
<path d="M432 40H448V226H432Z" fill="{c['wall']}"/>
<g><rect x="82" y="100" width="66" height="58" rx="3" fill="{c['sky']}" stroke="{c['frame']}" stroke-width="5"/>
{c['orb1']}<path d="M115 100V158M82 129H148" stroke="{c['frame']}" stroke-width="3"/></g>
<g transform="translate(204 5) scale(.85)"><rect x="478" y="98" width="82" height="58" rx="3" fill="{c['sky']}" stroke="{c['frame']}" stroke-width="5"/>
{c['orb2']}<path d="M519 98V156M478 127H560" stroke="{c['frame']}" stroke-width="3"/></g>
<path d="M176 176H372V183H176Z" fill="{c['wood']}"/><path d="M186 183V212M362 183V212" stroke="{c['wood']}" stroke-width="7"/>
<rect x="212" y="104" width="104" height="62" rx="5" fill="{c['device']}"/><path d="M256 166H272V174H284V177H244V174H256Z" fill="{c['device']}"/>
<rect x="328" y="138" width="26" height="38" rx="3" fill="{c['device']}"/><circle cx="341" cy="147" r="2.5" fill="{c['wall']}"/>
<path d="M192 176V150L204 134" fill="none" stroke="{c['frame']}" stroke-width="4" stroke-linecap="round"/><path d="M196 124L216 138L202 146Z" fill="{lit}"/>
<path d="M586 212V156Q586 142 600 142H632Q646 142 646 156V178H706V166Q706 156 716 156T726 166V212Z" fill="{c['sofa']}"/>
<path d="M600 178H706V194H600Z" fill="{c['cushion']}"/>
<path d="M744 178H812V184H744Z" fill="{c['wood']}"/><path d="M752 184V212M804 184V212" stroke="{c['wood']}" stroke-width="5"/>
<path d="M746 172H810L814 178H742Z" fill="{c['device']}"/><rect x="750" y="130" width="56" height="42" rx="4" fill="{c['device']}"/>
<path d="M402 154H478V160H402Z" fill="{c['wood']}"/><rect x="410" y="136" width="60" height="18" rx="4" fill="{c['device']}"/><path d="M419 136V112M461 136V112" stroke="{c['device']}" stroke-width="4" stroke-linecap="round"/><circle cx="420" cy="145" r="2.500" fill="{c['led']}"/><circle cx="429" cy="145" r="2.500" fill="{c['led']}"/>
<path d="M62 212L66 190H82L86 212Z" fill="{c['pot']}"/><path d="M74 190Q58 176 62 166Q76 172 74 190Q74 168 86 162Q92 178 74 190Z" fill="{c['leaf']}"/>
</svg>'''
day = dict(led="#8FC4EA", line="#B9C6CF", roof="#3E5668", wall="#D8E1E7", rooma="#F7FAFB", roomb="#EAF1F5", skirt="#C8D4DC", sky="#A9D3EE", frame="#8397A5",
  orb1='<circle cx="132" cy="113" r="7" fill="#F6C445"/>', orb2='<path d="M488 140Q492 130 502 134Q508 124 518 132Q528 130 528 140Z" fill="#FFFFFF"/>',
  art="#FFFFFF", arthill="#6FA38B", wood="#8A6A4C", device="#22394A", lamp="#8397A5", sofa="#2E6F8E", cushion="#4A8EAE", pot="#B08A66", leaf="#4C8C6B")
night = dict(led="#8FC4EA", line="#2B4152", roof="#8AA0B0", wall="#2A3F4F", rooma="#1D303E", roomb="#192A37", skirt="#33495A", sky="#0C1722", frame="#5F7687",
  orb1='<path d="M136 107A8 8 0 1 0 140 120A9 9 0 0 1 136 107Z" fill="#F3E9BE"/>', orb2='<circle cx="494" cy="112" r="1.8" fill="#F3E9BE"/><circle cx="538" cy="108" r="1.4" fill="#F3E9BE"/><circle cx="530" cy="140" r="1.8" fill="#F3E9BE"/><circle cx="502" cy="138" r="1.3" fill="#F3E9BE"/>',
  art="#24394A", arthill="#4F8871", wood="#7A6350", device="#0D1922", lamp="#F6C445", sofa="#2B647F", cushion="#397894", pot="#8F7359", leaf="#4C8C6B")
w("scene-day.svg", scene(day)); w("scene-night.svg", scene(night))

for n, d in {"wave-left": "M12 3Q-2 20 12 37", "wave-right": "M4 3Q18 20 4 37"}.items():
    w(n + ".svg", f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 40" fill="none" stroke="#000" stroke-width="5" stroke-linecap="round"><path d="{d}"/></svg>')

I = {
"home":"M4 11L12 4L20 11V20H14V14H10V20H4Z",
"laptop":"M5 5H19V15H5ZM2.5 19H21.5",
"desktop":"M3 4H21V16H3ZM9 20H15M12 16V20",
"check":"M5 12.5L10 17.5L19.5 7",
"shield":"M12 3L20 6V12C20 16.5 16.5 19.8 12 21C7.500 19.800 4 16.500 4 12V6Z M8.5 12L11 14.500L15.500 10",
"gear":"M4 7H13M17 7H20M4 17H7M11 17H20M15 4.500V9.500M9 14.500V19.500",
"lock":"M6 11H18V20H6ZM8.500 11V8A3.500 3.500 0 0 1 15.500 8V11",
"unlock":"M6 11H18V20H6ZM8.500 11V8A3.500 3.500 0 0 1 15 6.500",
"wifi":"M3 9.500C8 5 16 5 21 9.500M6 13C9.500 10 14.500 10 18 13M9 16.500C10.800 15 13.200 15 15 16.500M12 20V20.010",
"cable":"M7 3V8M12 3V8M17 3V8M5 8H19V14H15V21H9V14H5Z",
"plus":"M12 5V19M5 12H19","trash":"M5 7H19M10 7V4H14V7M7 7L8 20H16L17 7",
"play":"M7 4.500L19 12L7 19.500Z","stop":"M6 6H18V18H6Z","x":"M6 6L18 18M18 6L6 18",
"full":"M4 9V4H9M15 4H20V9M20 15V20H15M9 20H4V15","chart":"M4 20V12M10 20V5M16 20V14M21 20H3",
"clip":"M8 5H5V21H19V5H16M8 3H16V7H8Z","mouse":"M12 3A6 6 0 0 1 18 9V15A6 6 0 0 1 6 15V9A6 6 0 0 1 12 3ZM12 7V11",
"screens":"M3 5H15V14H3ZM9 18H21V9","refresh":"M20 5V10H15M19.500 10A8 8 0 1 0 20 14","key":"M3 7H21V17H3ZM7 13.500H17M7 10H7.010M11 10H11.010M15 10H15.010",
"warn":"M12 4L21.500 20H2.500ZM12 10V14.500M12 17.300V17.310","search":"M10.500 4A6.500 6.500 0 1 1 10.500 17A6.500 6.500 0 1 1 10.500 4M15.500 15.500L21 21",
"sun":"M12 8A4 4 0 1 1 12 16A4 4 0 1 1 12 8M12 2.500V4.500M12 19.500V21.500M2.500 12H4.500M19.500 12H21.500M5.300 5.300L6.700 6.700M17.300 17.300L18.700 18.700M18.700 5.300L17.300 6.700M6.700 17.300L5.300 18.700",
"moon":"M19.500 14.500A8 8 0 1 1 9.500 4.500A6.500 6.500 0 0 0 19.500 14.500Z","auto":"M12 3.500A8.500 8.500 0 1 1 12 20.500A8.500 8.500 0 1 1 12 3.500V20.500M12 8H17.500M12 12H20M12 16H17.500",
"power":"M12 3V12M7 6.500A7.500 7.500 0 1 0 17 6.500","numbers":"M4 5H20V19H4ZM8 9.500H16M8 14.500H13",
"help":"M12 3.500A8.500 8.500 0 1 1 12 20.500A8.500 8.500 0 1 1 12 3.500M9.500 9.500A2.500 2.500 0 1 1 12 12.500V13.500M12 16.800V16.810"}
for n,d in I.items():
    w(f"icons/{n}.svg", f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="{d}"/></svg>')

def app(kind):
    dev = '<rect x="58" y="96" width="140" height="84" rx="10" fill="#fff"/><path d="M116 180H140V196H160V204H96V196H116Z" fill="#fff"/>' if kind=="host" else '<rect x="70" y="100" width="116" height="78" rx="9" fill="#fff"/><path d="M50 188H206L212 202H44Z" fill="#fff"/>'
    bg = "#1B4F72" if kind=="host" else "#2A7A5B"
    s = f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 256 256"><path d="M128 14L240 82V222Q240 240 222 240H34Q16 240 16 222V82Z" fill="{bg}" stroke="{bg}" stroke-width="16" stroke-linejoin="round"/>{dev}<path d="M16 222H240" stroke="#F2C230" stroke-width="12"/><path d="M40 222H64M88 222H112M136 222H160M184 222H208" stroke="#4CAF6E" stroke-width="12"/></svg>'
    w(f"app-{kind}.svg", s)
    pngs=[]
    for z in (16,24,32,48,64,256):
        o=f"/tmp/icon-{kind}-{z}.png"
        import cairosvg; cairosvg.svg2png(bytestring=s.encode(), write_to=o, output_width=z, output_height=z)
        pngs.append((z,open(o,"rb").read()))
    out=struct.pack("<HHH",0,1,len(pngs)); off=6+16*len(pngs)
    for z,b in pngs:
        out+=struct.pack("<BBBBHHII",z%256,z%256,0,0,1,32,len(b),off); off+=len(b)
    open(os.path.join(here,f"{kind}.ico"),"wb").write(out+b"".join(b for _,b in pngs))
app("host"); app("client")
