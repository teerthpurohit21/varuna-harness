//! Pictures that a model looks at.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use wiremock::{Request, ResponseTemplate};

use crate::harness::{Model, Place, Terminal, call, over_mcp, said, says};

const PLACE: &[u8] = b"48.8584N";

/// A JPEG that says where it was taken.
fn photo(place: &Place) {
    let mut bytes = Vec::new();
    let picture = image::RgbImage::from_fn(64, 48, |x, y| image::Rgb([x as u8, y as u8, 9]));
    let mut out = std::io::Cursor::new(&mut bytes);
    picture
        .write_to(&mut out, image::ImageFormat::Jpeg)
        .unwrap();
    let length = u16::try_from(PLACE.len() + 2).unwrap().to_be_bytes();
    let bytes = [&bytes[..2], b"\xff\xe1", &length, PLACE, &bytes[2..]].concat();
    std::fs::write(place.project().join("photo.jpg"), bytes).unwrap();
}

/// Reads the photo, and then says what it was sent.
fn looks(takes: usize) -> Model {
    Model::with(move |request: &Request| {
        let body: Value = request.body_json().unwrap();
        let messages = body["messages"].as_array().unwrap();
        let shown = sent(request).len();
        if shown > takes {
            let error = json!({"error": {"message": "image input is not supported"}});
            return ResponseTemplate::new(400).set_body_json(error);
        }
        says(&match messages.iter().any(|one| one["role"] == "tool") {
            true => json!({"content": format!("I saw {shown}.")}),
            false => call("read", json!({"path": "photo.jpg"})),
        })
    })
}

/// The pictures in a request.
fn sent(request: &Request) -> Vec<Vec<u8>> {
    let body: Value = request.body_json().unwrap();
    let messages = body["messages"].as_array().unwrap().iter();
    let parts = messages
        .filter_map(|one| one["content"].as_array())
        .flatten();
    let pictures = parts.filter_map(|part| part["image_url"]["url"].as_str());
    let decoded = pictures.map(|url| STANDARD.decode(url.split_once("base64,").unwrap().1));
    decoded.map(Result::unwrap).collect()
}

/// A run with a model that no list knows, at an address of the user's own.
fn run(place: &Place, model: &Model, args: &[&str]) -> String {
    place.config(&format!(
        "[providers.lan]\nbase_url = \"{}/v1\"\n",
        model.address()
    ));
    let mut command = place.varuna(&["run", "x", "--model", "lan/m"]);
    let out = command.args(args).output().unwrap();
    said(&out.stdout) + &said(&out.stderr)
}

fn has(bytes: &[u8], part: &[u8]) -> bool {
    bytes.windows(part.len()).any(|window| window == part)
}

#[test]
fn a_model_sees_a_picture_that_it_reads() {
    let (model, place) = (looks(9), Place::new());
    photo(&place);
    let shown = run(&place, &model, &["--output-format", "json"]);
    assert!(shown.contains("I saw 1."), "{shown}");
    let requests = model.requests();
    let pictures = sent(requests.last().unwrap());
    let seen = image::load_from_memory(&pictures[0]).unwrap();
    assert_eq!((seen.width(), seen.height()), (64, 48));
    assert!(!has(&pictures[0], PLACE), "it says where it was taken");

    // The history and the events name it, and its content is in a file of its own.
    let content = STANDARD.encode(&pictures[0]);
    let store = place.project().join(".varuna");
    let history = std::fs::read_dir(store.join("sessions")).unwrap();
    let history = history.map(|file| file.unwrap().path());
    let history = history.filter(|file| file.extension().is_some_and(|end| end == "jsonl"));
    let history = std::fs::read_to_string(history.last().unwrap()).unwrap();
    assert!(history.contains("photo.jpg") && !history.contains(&content[..40]));
    assert!(!shown.contains(&content[..40]));
    let blobs = std::fs::read_dir(store.join("blobs")).unwrap();
    let blobs: Vec<_> = blobs
        .map(|file| std::fs::read(file.unwrap().path()).unwrap())
        .collect();
    assert!(blobs.contains(&pictures[0]));
}

#[test]
fn a_model_that_refuses_a_picture_goes_on_without_it() {
    let (model, place) = (looks(0), Place::new());
    photo(&place);
    let shown = run(&place, &model, &[]);
    assert!(shown.contains("I saw 0."), "{shown}");
    assert!(shown.contains("asking again without photo.jpg"), "{shown}");
    let requests = model.requests();
    assert_eq!(requests.len(), 3);
    assert!(said(&requests[2].body).contains("photo.jpg was not sent"));
}

#[test]
fn a_model_that_cannot_see_is_told_so_and_nothing_stops() {
    // The stand-in for Ollama lists only tools among what the model can do.
    let (model, place) = (looks(0), Place::new());
    photo(&place);
    let out = model.run(&place, &[]).output().unwrap();
    assert!(out.status.success() && said(&out.stdout).contains("I saw 0."));
    let requests = model.requests();
    let asked: Vec<_> = requests
        .iter()
        .filter(|one| one.url.path() != "/api/show")
        .collect();
    assert_eq!(asked.len(), 2);
    assert!(said(&asked[1].body).contains("this model takes no pictures"));
}

#[test]
fn a_picture_that_a_rule_forbids_is_not_opened() {
    let (model, place) = (looks(9), Place::new());
    photo(&place);
    let config = format!(
        "[permissions]\ndeny = [\"read(*.jpg)\"]\n[providers.lan]\nbase_url = \"{}/v1\"\n",
        model.address()
    );
    place.config(&config);
    let out = place
        .varuna(&["run", "x", "--model", "lan/m"])
        .output()
        .unwrap();
    assert!(
        said(&out.stdout).contains("I saw 0."),
        "{}",
        said(&out.stderr)
    );
    assert!(!place.project().join(".varuna/blobs").exists());
}

#[test]
fn a_chat_that_goes_on_shows_its_pictures_again() {
    let (model, place) = (looks(9), Place::new());
    photo(&place);
    run(&place, &model, &[]);
    // Our copy counts, not the file.
    std::fs::remove_file(place.project().join("photo.jpg")).unwrap();
    let shown = run(&place, &model, &["--resume"]);
    assert!(shown.contains("I saw 1."), "{shown}");

    let blobs = std::fs::read_dir(place.project().join(".varuna/blobs")).unwrap();
    for blob in blobs.map(|file| file.unwrap().path()) {
        if blob.extension().is_some() {
            std::fs::write(blob, "something else").unwrap();
        }
    }
    let shown = run(&place, &model, &["--resume"]);
    assert!(shown.contains("I saw 0."), "{shown}");
    let last = model.requests().pop().unwrap();
    assert!(said(&last.body).contains("photo.jpg is no longer here"));
}

#[test]
fn another_agent_gets_the_picture_that_it_reads_over_mcp() {
    let place = Place::new();
    photo(&place);
    let result = over_mcp(&place, &[], "read", json!({"path": "photo.jpg"}));
    let content = &result["content"];
    assert_eq!(content[0]["text"], "[Picture photo.jpg, 64x48]");
    assert_eq!(content[1]["type"], "image");
    let bytes = STANDARD
        .decode(content[1]["data"].as_str().unwrap())
        .unwrap();
    let kind = image::guess_format(&bytes).unwrap();
    assert_eq!(content[1]["mimeType"], kind.to_mime_type());
    assert!(!has(&bytes, PLACE), "it says where it was taken");
}

const REPORT: &[u8] = include_bytes!("../pdf/plain.pdf");
const LOCKED: &[u8] = include_bytes!("../pdf/r6_locked.pdf");

#[test]
fn a_task_can_bring_a_picture_and_a_pdf() {
    let place = Place::new();
    let model = Model::saying(vec![json!({"content": "Seen."})]);
    photo(&place);
    std::fs::write(place.project().join("report.pdf"), REPORT).unwrap();
    let shown = run(&place, &model, &["--file", "photo.jpg", "-f", "report.pdf"]);
    assert!(shown.contains("Seen."), "{shown}");
    let request = model.requests().remove(0);
    let pictures = sent(&request);
    assert_eq!(pictures.len(), 1);
    assert!(!has(&pictures[0], PLACE), "it says where it was taken");
    let body: Value = request.body_json().unwrap();
    let asked = body["messages"].as_array().unwrap().last().unwrap();
    let text = asked["content"][0]["text"].as_str().unwrap();
    assert!(
        text.ends_with("x\n\n[Picture photo.jpg, 64x48]\n\n[PDF report.pdf]"),
        "{text}"
    );
    let file = &asked["content"][2]["file"];
    assert_eq!(file["filename"], "report.pdf");
    let data = file["file_data"].as_str().unwrap();
    let data = data.strip_prefix("data:application/pdf;base64,").unwrap();
    assert_eq!(STANDARD.decode(data).unwrap(), REPORT);
}

#[test]
fn a_file_that_cannot_go_along_stops_the_task_before_anything_is_sent() {
    let place = Place::new();
    let model = Model::saying(vec![json!({"content": "Seen."})]);
    photo(&place);
    place.write("notes.txt", "text\n");
    place.write("secret.png", "\u{89}PNG");
    std::fs::write(place.project().join("broken.png"), b"\x89PNG\r\n\x1a\nno").unwrap();
    std::fs::write(place.project().join("locked.pdf"), LOCKED).unwrap();
    let large = std::fs::File::create(place.project().join("large.pdf")).unwrap();
    large.set_len(20_000_001).unwrap();
    place.config(&format!(
        "[permissions]\ndeny = [\"read(secret.png)\"]\n[providers.lan]\nbase_url = \"{}/v1\"\n",
        model.address()
    ));
    for (name, why) in [
        ("notes.txt", "Name other files in the task"),
        ("none.png", "No such file"),
        ("broken.png", "it is damaged"),
        ("locked.pdf", "it needs a password"),
        ("large.pdf", "it has 21 MB, and 20 MB is the most"),
        ("secret.png", "is denied by the rule"),
        (".", "it is no file"),
    ] {
        // The good one does not go alone either.
        let args = [
            "run",
            "x",
            "--model",
            "lan/m",
            "-f",
            "photo.jpg",
            "-f",
            name,
        ];
        let out = place
            .varuna(&args)
            .args(["--output-format", "json"])
            .output()
            .unwrap();
        let told = said(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{name}: {told}");
        assert!(told.contains(&format!("{name}: ")), "{name}: {told}");
        assert!(told.contains(why), "{name}: {told}");
        assert!(said(&out.stdout).contains(why), "{name}, for a script");
    }
    assert!(model.requests().is_empty());
}

#[test]
fn a_model_that_cannot_see_gets_no_question_about_a_picture() {
    // The stand-in for Ollama can only use tools.
    let place = Place::new();
    let model = Model::saying(vec![json!({"content": "Seen."})]);
    photo(&place);
    std::fs::write(place.project().join("report.pdf"), REPORT).unwrap();
    for (file, kind) in [("photo.jpg", "pictures"), ("report.pdf", "PDFs")] {
        let out = model.run(&place, &["-f", file]).output().unwrap();
        let told = said(&out.stdout);
        assert_eq!(out.status.code(), Some(2), "{told}");
        let why = format!("ollama/x takes no {kind}, so nothing was sent. Pick another model");
        assert!(told.contains(&why), "{told}");
    }
    let requests = model.requests();
    assert!(requests.iter().all(|one| one.url.path() == "/api/show"));
}

#[test]
fn the_user_hears_once_what_the_model_no_longer_sees() {
    // Two steps, so two requests without the picture.
    let model = Model::with(|request: &Request| {
        let asked = said(&request.body);
        says(&match asked.contains("again") && !asked.contains("a.txt") {
            true => call("read", json!({"path": "a.txt"})),
            false => json!({"content": "Done."}),
        })
    });
    let place = Place::new();
    photo(&place);
    place.write("a.txt", "text\n");
    run(&place, &model, &["-f", "photo.jpg"]);
    std::fs::remove_dir_all(place.project().join(".varuna/blobs")).unwrap();
    let mut command = place.varuna(&["run", "again", "--model", "lan/m", "--resume"]);
    let told = said(&command.output().unwrap().stderr);
    assert_eq!(model.requests().len(), 3, "{told}");
    assert_eq!(
        told.matches("no longer sees photo.jpg").count(),
        1,
        "{told}"
    );
}

#[test]
fn another_agent_gets_a_pdf_over_mcp_as_a_file() {
    let place = Place::new();
    std::fs::write(place.project().join("a b.pdf"), REPORT).unwrap();
    let result = over_mcp(&place, &[], "read", json!({"path": "a b.pdf"}));
    let file = &result["content"][1]["resource"];
    assert_eq!(file["uri"], "file:///a%20b.pdf");
    assert_eq!(file["mimeType"], "application/pdf");
    let bytes = STANDARD.decode(file["blob"].as_str().unwrap()).unwrap();
    assert_eq!(bytes, REPORT);
}

#[test]
fn a_picture_dropped_on_the_chat_goes_along_and_is_there_when_it_is_opened_again() {
    let place = Place::new().trusted();
    photo(&place);
    let model = Model::with(|request: &Request| {
        says(&json!({"content": format!("I saw {}.", sent(request).len())}))
    });
    place.config(&format!(
        "[providers.lan]\nbase_url = \"{}/v1\"\n",
        model.address()
    ));
    let dropped = place.project().join("photo.jpg");
    let dropped = format!("\u{1b}[200~'{}'\u{1b}[201~", dropped.display());
    let mut terminal = Terminal::start(place.varuna(&["--model", "lan/m"]), "", None);
    terminal.wait_for("what shall we make?");
    terminal.press(&format!("why is {dropped}"));
    let shown = terminal.press_until("", "Image 1  photo.jpg  64×48");
    assert!(shown.contains("❯ why is [Image 1]"), "{shown}");
    terminal.press("so dark?\r");
    terminal.press_until("", "I saw 1.");
    terminal.press("\u{4}");
    let (_, seen) = terminal.end();
    let id = seen.rsplit("--resume ").next().unwrap();
    let mut id = id.split(|c: char| !c.is_ascii_alphanumeric() && c != '-');
    let id = id.next().unwrap().to_owned();

    // The picture itself is not needed any more.
    std::fs::remove_file(place.project().join("photo.jpg")).unwrap();
    let mut terminal = Terminal::start(place.varuna(&["--resume", &id]), "", None);
    let shown = terminal.press_until("", "I saw 1.");
    assert!(shown.contains("Image 1  photo.jpg  64×48"), "{shown}");
    terminal.press("again, [Image 1]\r");
    terminal.press_until("", "I saw 2.");
    terminal.press("\u{4}");
    terminal.end();
}
