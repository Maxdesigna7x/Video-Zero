use media_zero::*;
pub fn window() -> Ui {
    Ui {
        width: 460,
        height: 390,
        cursor: (0, 0),
        mods: 0,
        max: false,
        fullscreen: false,
        suspended: false,
        repeat: false,
        quit: false,
        redraw: true,
        action: Action::None,
        min: (460, 390),
        fixed: false,
        focus: true,
    }
}
pub fn draw(app: &mut impl App, u: &Ui) {
    for k in [1, 2] {
        let mut p = vec![0; (u.width * u.height * k * k) as usize];
        let mut font = Type::new(false);
        let mut c = Canvas {
            p: &mut p,
            w: u.width,
            h: u.height,
            k,
            font: &mut font,
        };
        app.draw(u, &mut c, 0, true);
        assert!(p.iter().any(|v| v.to_be_bytes()[1..].iter().all(|&n| n >= 215)));
    }
}

#[test]
fn overlays_and_corners(){
    let mut font=Type::new(false);
    for k in 1..=4 {
        let mut p=vec![0xffe0c080; (100*100*k*k) as usize];
        let mut c=Canvas{p:&mut p,w:100,h:100,k,font:&mut font};
        overlay(&mut c,Rect(20,20,60,60),10,0,128);
        window_corners(&mut c);
        let width=c.stride() as usize;
        let center=(width/2)*width+width/2;
        assert_eq!(c.p[center],0xff706040);
        for i in [0,width-1,width*width-1,width*(width-1)]{assert_eq!(c.p[i],0)}
        assert_eq!(c.p[width/2],0xffe0c080);
        assert!(c.p[..width*15*k as usize].iter().any(|p| (1..255).contains(&(p>>24))));
        for name in ["restart","resume","details","install","retry","anyway","play","pause","muted","low","medium","high","zoom-in","crop","back","forward","settings"]{
            c.p.fill(0xff000000);
            symbol(&mut c,Rect(30,30,40,40),name);
            assert!(c.p.iter().any(|p|p&255>160),"{name} escala {k}");
        }
    }
}
