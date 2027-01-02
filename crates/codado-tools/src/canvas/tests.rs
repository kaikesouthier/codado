use super::*;
use engine::{allowed, file, page_url};

fn look(source: Source) -> Look {
    Look { source, size: size("desktop").unwrap(), dark: false, whole: false, outline: false, daemon_port: Some(4100), steps: vec![], said: vec![] }
}

#[test]
fn sizes_by_name_and_number() {
    assert_eq!(size("Phone").unwrap().width, 390);
    assert!(size("phone").unwrap().phone && !size("tablet").unwrap().phone);
    let s = size("1080 x 1350px").unwrap();
    assert_eq!((s.name.as_str(), s.width, s.height, s.phone), ("1080x1350", 1080, 1350, false));
    for bad in ["", "huge", "10x10", "9000x100", "1080"] {
        assert!(size(bad).is_err(), "{bad}");
    }
    let n = CanvasTool.normalize(json!({"file": "a.html", "size": "desktop, phone"})).unwrap();
    assert_eq!(n, json!({"path": "a.html", "sizes": ["desktop", "phone"]}));
}

#[test]
fn steps_as_models_write_them() {
    for (text, want) in [
        ("scroll 50%", Step::Share(50.0)),
        ("scroll to 1200px", Step::Pixel(1200.0)),
        ("25%", Step::Share(25.0)),
        ("scroll bottom", Step::Share(100.0)),
        ("scroll #prices", Step::To("#prices".into())),
        ("click: .menu > button", Step::Click(".menu > button".into())),
        ("hover .card", Step::Hover(".card".into())),
        ("set #range 80", Step::Set("#range 80".into())),
        ("set input[name=a] = Maren Holt", Step::Set("input[name=a] = Maren Holt".into())),
        ("zoom .logo", Step::Zoom(".logo".into())),
        ("film", Step::Film(1500)),
        ("film 900ms", Step::Film(900)),
        ("key Escape", Step::Key("Escape".into())),
        ("wait 400ms", Step::Wait(400)),
    ] {
        assert_eq!(step(text).unwrap(), want, "{text}");
    }
    for bad in ["", "scroll", "click", "wait 99999", "dance", "scroll-by 5", "set #a", "film 20", "zoom"] {
        assert!(step(bad).is_err(), "{bad}");
    }
    let n = CanvasTool.normalize(json!({"path": "a.html", "steps": "click #x, .y, set #q 1,2, 50%, scroll 300"})).unwrap();
    assert_eq!(n["steps"], json!(["click #x, .y", "set #q 1, 2", "50%", "scroll 300"]));
}

#[test]
fn only_pages_of_this_computer_are_addresses() {
    assert!(address("index.html").is_none() && address("C:\\a\\b.html").is_none());
    assert!(address("localhost:5173").unwrap().is_ok());
    assert!(address("http://127.0.0.1:3000/a").unwrap().is_ok());
    for bad in ["https://example.com", "http://192.168.1.4/", "file:///c:/x.html", "http://localhost.example.com/"] {
        assert!(address(bad).unwrap().is_err(), "{bad}");
    }
}

#[test]
fn a_page_reaches_only_its_own_files_and_known_hosts() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("site");
    std::fs::create_dir_all(root.join("img")).unwrap();
    std::fs::write(root.join("a b.html"), "x").unwrap();
    std::fs::write(root.join("img/é.png"), "x").unwrap();
    std::fs::write(root.join(".env"), "KEY=1").unwrap();
    std::fs::write(root.join("main.rs"), "x").unwrap();
    std::fs::write(dir.path().join("out.html"), "x").unwrap();
    assert!(file(&root, "/a%20b.html").unwrap().0.starts_with("text/html"));
    assert!(file(&root, "/img/%C3%A9.png").is_ok());
    for bad in ["/.env", "/../out.html", "/%2e%2e/out.html", "/..%5Cout.html", "/main.rs", "/img", "/none.css", "/C:/Windows/win.ini"] {
        assert!(file(&root, bad).is_err(), "{bad}");
    }
    assert_eq!(page_url(&root, &root.join("img").join("é.png")), format!("http://{}/img/%C3%A9.png", engine::HOST));

    let f = look(Source::File { root: root.clone(), path: root.join("a b.html") });
    let dev = look(Source::Local(Url::parse("http://localhost:5173/").unwrap()));
    let ok = |l: &Look, u: &str, m: &str| allowed(&Url::parse(u).unwrap(), m, l);
    assert!(ok(&f, "https://fonts.googleapis.com/css2?family=X", "GET"));
    assert!(!ok(&f, "https://fonts.googleapis.com/", "POST"));
    assert!(!ok(&f, "http://fonts.googleapis.com/", "GET"));
    for bad in ["https://evil.example/?d=1", "http://localhost:3000/", "https://fonts.googleapis.com.evil.example/", "file:///etc/passwd"] {
        assert!(!ok(&f, bad, "GET"), "{bad}");
    }
    assert!(ok(&dev, "http://localhost:3000/api", "POST"));
    assert!(!ok(&dev, "http://localhost:4100/", "GET"), "codado itself");
    assert!(!ok(&dev, "http://10.0.0.2/", "GET"));
}

#[test]
fn changes_to_what_is_shown_say_so() {
    let (a, b) = (SessionId::from("ses_canvas_a"), SessionId::from("ses_canvas_b"));
    let dir = tempfile::tempdir().unwrap();
    let page = dir.path().join("index.html");
    SHOWN.lock().unwrap().insert(a.clone(), page.clone());
    assert!(reminder(&a, &page).contains("canvas"));
    assert!(reminder(&a, &dir.path().join("css").join("x.css")).contains("canvas"));
    assert_eq!(reminder(&a, &dir.path().join("notes.md")), "");
    assert_eq!(reminder(&b, &page), "");
    forget_session(&a);
    assert_eq!(reminder(&a, &page), "");
}

#[test]
fn faint_text_over_a_picture_is_told_from_its_pixels() {
    // Left half dark, right half light.
    let img = image::RgbImage::from_fn(200, 40, |x, _| if x < 100 { image::Rgb([20, 20, 20]) } else { image::Rgb([230, 230, 230]) });
    let text = |x: u32, w: u32, c: u8| json!({"x": x, "y": 10, "w": w, "h": 20, "c": [c, c, c], "a": 1.0, "need": 4.5, "text": "Hi", "where": "h1"});
    assert!(engine::faint(&img, &[text(0, 90, 255), text(110, 80, 0)]).is_empty());
    let bad = engine::faint(&img, &[text(0, 90, 60), text(20, 170, 255)]);
    assert_eq!(bad.len(), 2, "{bad:?}");
    assert!(bad[0]["seen"] == "#3c3c3c" && bad[0]["behind"] == "#141414", "{}", bad[0]);
    // Outside the picture: nothing to say.
    assert!(engine::faint(&img, &[text(500, 20, 0)]).is_empty());
}
