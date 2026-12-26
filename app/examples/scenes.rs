//! Shows the house picture in every situation, for looking it over.

slint::slint! {
    #[edition = "1.19"]
    import { House, Wire, Link } from "ui/parts.slint";
    import { Theme } from "ui/theme.slint";
    export { Theme }
    component Pair inherits HorizontalLayout {
        in property <Wire> mode; in property <Link> d; in property <Link> l; in property <bool> h;
        House { width: 900px; mode: root.mode; desk-link: root.d; lap-link: root.l; at-desktop: root.h; sharing: root.h; }
    }
    export component Scenes inherits Window {
        width: 1800px; height: 1390px;
        background: Theme.page;
        GridLayout {
            Row { Pair { mode: Wire.connected; d: Link.cable; l: Link.cable; } Pair { mode: Wire.connected; d: Link.cable; l: Link.wifi; } }
            Row { Pair { mode: Wire.connected; d: Link.wifi; l: Link.cable; } Pair { mode: Wire.connected; d: Link.wifi; l: Link.wifi; } }
            Row { Pair { mode: Wire.broken; d: Link.cable; l: Link.wifi; } Pair { mode: Wire.broken; d: Link.cable; l: Link.wifi; h: true; } }
            Row { Pair { mode: Wire.waiting; d: Link.wifi; l: Link.unknown; h: true; } Pair { mode: Wire.idle; d: Link.unknown; l: Link.wifi; } }
            Row { Pair { mode: Wire.idle; d: Link.unknown; l: Link.cable; } Pair { mode: Wire.blocked; d: Link.cable; l: Link.wifi; h: true; } }
        }
    }
}

fn main() {
    let w = Scenes::new().unwrap();
    if std::env::args().any(|a| a == "dark") {
        w.global::<Theme>().set_choice(2);
    }
    w.run().unwrap();
}
