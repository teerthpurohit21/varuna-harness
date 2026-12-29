//! Pictures that a model looks at.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use wiremock::{Request, ResponseTemplate};

use crate::harness::{Model, Place, call, over_mcp, said, says};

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
    assert!(
        shown.contains("asking again without the picture"),
        "{shown}"
    );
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
