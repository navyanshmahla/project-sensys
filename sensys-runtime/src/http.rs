//! The decision model over HTTP: a client for a *decisions API*, the
//! interface System 1 decision models are served behind (TypeSafe's
//! `/v1/systemone`, which llama.cpp, vLLM, Ollama and others also serve).
//!
//! One request carries a state and every question about it:
//!
//! ```text
//! POST {base_url}{path}            Authorization: Bearer {api_key}
//! {"model": "...", "state": "...",
//!  "questions": {"<name>": {"type": "noul", "instructions": "..."}}}
//!
//! {"answers": {"<name>": {"type": "noul", "noul": 0.97}}}
//! ```
//!
//! `noul` is the probability that the answer is yes. The API has no system
//! prompt of its own, so a question's `instructions` are the program's
//! system prompt followed by the question (`Question::instructions`).
//!
//! A server with another shape is another `Judge`.

use crate::judge::{valid, Answers, Judge, Question};
use serde_json::{json, Map, Value as Json};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

#[derive(Clone)]
pub struct Decisions {
    base_url: String,
    path: String,
    model: String,
    api_key: Option<String>,
    retries: u32,
    timeout: Duration,
    max_state_chars: Option<usize>,
    agent: ureq::Agent,
}

impl Decisions {
    /// A client for the model `model` at `base_url`, on `/v1/systemone`,
    /// with two retries inside ten seconds.
    pub fn new(base_url: &str, model: &str) -> Self {
        Self {
            base_url: base_url.trim_end_matches('/').into(),
            path: "/v1/systemone".into(),
            model: model.into(),
            api_key: None,
            retries: 2,
            timeout: Duration::from_secs(10),
            max_state_chars: None,
            agent: ureq::AgentBuilder::new().build(),
        }
    }

    /// The endpoint's path, e.g. `/v1/decisions`.
    pub fn path(mut self, path: &str) -> Self {
        self.path = format!("/{}", path.trim_start_matches('/'));
        self
    }

    pub fn api_key(mut self, key: &str) -> Self {
        self.api_key = Some(key.into());
        self
    }

    /// How many times a failed request is tried again.
    pub fn retries(mut self, retries: u32) -> Self {
        self.retries = retries;
        self
    }

    /// The time one state's questions may take, retries included.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// The longest state the model takes. A longer one is asked about in
    /// overlapping pieces, and a question's answer is its most-yes piece.
    pub fn max_state_chars(mut self, chars: usize) -> Self {
        self.max_state_chars = Some(chars.max(16));
        self
    }

    /// One request, tried again on a failure that may pass (no connection,
    /// a timeout, 429, 5xx) until `deadline`.
    fn request(&self, body: &str, deadline: Instant) -> Result<Json, String> {
        let url = format!("{}{}", self.base_url, self.path);
        let mut last = String::from("no time left");
        for attempt in 0..=self.retries {
            if attempt > 0 {
                // 100ms, 200ms, 400ms, ... but never past the deadline.
                let wait = Duration::from_millis(100u64 << (attempt - 1).min(6));
                let left = deadline.saturating_duration_since(Instant::now());
                std::thread::sleep(wait.min(left));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let mut request = self.agent.post(&url).timeout(left).set("Content-Type", "application/json");
            if let Some(key) = &self.api_key {
                request = request.set("Authorization", &format!("Bearer {key}"));
            }
            match request.send_string(body) {
                Ok(response) => {
                    let text = response.into_string().map_err(|e| format!("unreadable response: {e}"))?;
                    return serde_json::from_str(&text).map_err(|e| format!("the response is not JSON: {e}"));
                }
                Err(ureq::Error::Status(code, _)) if code == 429 || code >= 500 => {
                    last = format!("HTTP {code}");
                }
                // The request itself is wrong: asking again will not help.
                Err(ureq::Error::Status(code, response)) => {
                    let detail: String = response.into_string().unwrap_or_default().chars().take(200).collect();
                    return Err(format!("HTTP {code}: {}", detail.trim()));
                }
                Err(ureq::Error::Transport(error)) => last = error.to_string(),
            }
        }
        Err(last)
    }

    /// The questions about one piece of state.
    fn ask_piece(&self, state: &str, questions: &[Question], deadline: Instant) -> Answers {
        let asked: Map<String, Json> = questions
            .iter()
            .map(|q| (q.name.clone(), json!({"type": "noul", "instructions": q.instructions()})))
            .collect();
        let body = json!({"model": self.model, "state": state, "questions": asked}).to_string();
        let response = self.request(&body, deadline);
        questions
            .iter()
            .map(|q| {
                let answer = match &response {
                    Err(error) => Err(error.clone()),
                    Ok(json) => match json["answers"][&q.name]["noul"].as_f64() {
                        Some(p) if valid(p) => Ok(p),
                        Some(p) => Err(format!("{p} is not a probability")),
                        None => Err("the response has no `noul` for it".into()),
                    },
                };
                (q.name.clone(), answer)
            })
            .collect()
    }
}

/// `state` in pieces of at most `size` characters, each starting an eighth
/// of a piece before the last one ended, so nothing short is cut in two.
fn pieces(state: &str, size: usize) -> Vec<&str> {
    let starts: Vec<usize> = state.char_indices().map(|(at, _)| at).collect();
    if starts.len() <= size {
        return vec![state];
    }
    let step = size - size / 8;
    let mut pieces = Vec::new();
    let mut from = 0;
    loop {
        let to = from + size;
        if to >= starts.len() {
            pieces.push(&state[starts[from]..]);
            return pieces;
        }
        pieces.push(&state[starts[from]..starts[to]]);
        from += step;
    }
}

impl Judge for Decisions {
    fn ask(&mut self, state: &str, questions: &[Question]) -> Answers {
        let deadline = Instant::now() + self.timeout;
        let pieces = match self.max_state_chars {
            Some(size) => pieces(state, size),
            None => vec![state],
        };
        // Yes anywhere is yes: the highest probability over the pieces.
        // One unanswered piece leaves the question unanswered.
        let mut whole: BTreeMap<String, Result<f64, String>> = BTreeMap::new();
        for piece in pieces {
            for (name, answer) in self.ask_piece(piece, questions, deadline) {
                let merged = match (whole.remove(&name), answer) {
                    (None, answer) => answer,
                    (Some(Ok(a)), Ok(b)) => Ok(a.max(b)),
                    (Some(Err(error)), _) | (_, Err(error)) => Err(error),
                };
                whole.insert(name, merged);
            }
        }
        whole
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    /// What the fake server got: the request line, headers and body.
    type Seen = Arc<Mutex<Vec<(String, String, Json)>>>;

    /// A decisions server that answers each request with the next scripted
    /// `(status, body, delay in ms)`, and the last one from then on.
    fn server(script: Vec<(u16, String, u64)>) -> (String, Seen) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen: Seen = Arc::default();
        let log = seen.clone();
        std::thread::spawn(move || {
            for (index, stream) in listener.incoming().enumerate() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let (mut line, mut headers, mut length) = (String::new(), String::new(), 0usize);
                reader.read_line(&mut line).unwrap();
                loop {
                    let mut header = String::new();
                    reader.read_line(&mut header).unwrap();
                    if header.trim().is_empty() {
                        break;
                    }
                    if let Some(value) = header.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                    headers.push_str(&header);
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let body = serde_json::from_slice(&body).unwrap_or(Json::Null);
                log.lock().unwrap().push((line.trim().to_string(), headers, body));
                let (status, text, delay) = script[index.min(script.len() - 1)].clone();
                std::thread::sleep(Duration::from_millis(delay));
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                    text.len()
                );
            }
        });
        (url, seen)
    }

    fn questions() -> Vec<Question> {
        vec![
            Question { name: "pricing".into(), question: "Is this pricing?".into(), system: Some("You check support content.".into()) },
            Question { name: "rude".into(), question: "Is this rude?".into(), system: None },
        ]
    }

    fn answers(pricing: f64, rude: f64) -> String {
        json!({"model": "jev-1", "answers": {"pricing": {"type": "noul", "noul": pricing}, "rude": {"type": "noul", "noul": rude}}})
            .to_string()
    }

    #[test]
    fn one_request_carries_the_state_and_every_question() {
        let (url, seen) = server(vec![(200, answers(0.97, 0.01), 0)]);
        let mut model = Decisions::new(&url, "jev-latest").api_key("secret-key");
        let got = model.ask("our floor price is 40", &questions());
        assert_eq!(got, Answers::from([("pricing".into(), Ok(0.97)), ("rude".into(), Ok(0.01))]));
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].0, "POST /v1/systemone HTTP/1.1");
        assert!(seen[0].1.to_ascii_lowercase().contains("authorization: bearer secret-key"), "{}", seen[0].1);
        assert_eq!(
            seen[0].2,
            json!({"model": "jev-latest", "state": "our floor price is 40", "questions": {
                "pricing": {"type": "noul", "instructions": "You check support content.\n\nIs this pricing?"},
                "rude": {"type": "noul", "instructions": "Is this rude?"},
            }})
        );
    }

    #[test]
    fn the_path_is_configurable() {
        let (url, seen) = server(vec![(200, answers(0.5, 0.5), 0)]);
        Decisions::new(&url, "m").path("v1/decisions").ask("s", &questions());
        assert_eq!(seen.lock().unwrap()[0].0, "POST /v1/decisions HTTP/1.1");
        assert!(!seen.lock().unwrap()[0].1.to_ascii_lowercase().contains("authorization"));
    }

    #[test]
    fn a_passing_failure_is_tried_again() {
        let (url, seen) = server(vec![(503, "busy".into(), 0), (429, "slow down".into(), 0), (200, answers(0.9, 0.1), 0)]);
        let got = Decisions::new(&url, "m").ask("s", &questions());
        assert_eq!(got["pricing"], Ok(0.9));
        assert_eq!(seen.lock().unwrap().len(), 3);

        // Out of tries: no answer, and why.
        let (url, seen) = server(vec![(503, "busy".into(), 0)]);
        let got = Decisions::new(&url, "m").retries(1).ask("s", &questions());
        assert_eq!(got["pricing"], Err("HTTP 503".into()));
        assert_eq!(got["rude"], Err("HTTP 503".into()));
        assert_eq!(seen.lock().unwrap().len(), 2);

        // A wrong request is not repeated.
        let (url, seen) = server(vec![(401, "bad key".into(), 0)]);
        assert_eq!(Decisions::new(&url, "m").ask("s", &questions())["rude"], Err("HTTP 401: bad key".into()));
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_slow_or_absent_server_gives_no_answer_in_time() {
        let (url, _) = server(vec![(200, answers(0.9, 0.1), 2_000)]);
        let started = Instant::now();
        let got = Decisions::new(&url, "m").timeout(Duration::from_millis(300)).ask("s", &questions());
        assert!(got["pricing"].is_err(), "{got:?}");
        assert!(started.elapsed() < Duration::from_millis(1_500), "{:?}", started.elapsed());

        // Nothing is listening there.
        let free = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        let got = Decisions::new(&format!("http://{free}"), "m").retries(1).timeout(Duration::from_secs(2)).ask("s", &questions());
        assert!(got["pricing"].is_err());
    }

    #[test]
    fn a_response_that_does_not_answer_is_no_answer() {
        let half = json!({"answers": {"pricing": {"type": "noul", "noul": 1.5}, "rude": {"type": "choice", "choice": "yes"}}});
        let (url, _) = server(vec![(200, half.to_string(), 0)]);
        let got = Decisions::new(&url, "m").ask("s", &questions());
        assert_eq!(got["pricing"], Err("1.5 is not a probability".into()));
        assert_eq!(got["rude"], Err("the response has no `noul` for it".into()));

        let (url, _) = server(vec![(200, "<html>".into(), 0)]);
        assert!(Decisions::new(&url, "m").ask("s", &questions())["rude"].as_ref().unwrap_err().starts_with("the response is not JSON"));
    }

    #[test]
    fn a_long_state_is_asked_about_in_pieces() {
        assert_eq!(pieces("abcdefgh", 16), ["abcdefgh"]);
        let long: String = ('a'..='z').chain('a'..='n').collect();
        let cut = pieces(&long, 16);
        assert_eq!(cut, ["abcdefghijklmnop", "opqrstuvwxyzabcd", "cdefghijklmn"]);
        // Characters, not bytes.
        assert_eq!(pieces(&"é".repeat(20), 16).iter().map(|p| p.chars().count()).collect::<Vec<_>>(), [16, 6]);

        // The most-yes piece is the answer.
        let (url, seen) = server(vec![(200, answers(0.1, 0.2), 0), (200, answers(0.95, 0.1), 0), (200, answers(0.3, 0.05), 0)]);
        let got = Decisions::new(&url, "m").max_state_chars(16).ask(&long, &questions());
        assert_eq!(got, Answers::from([("pricing".into(), Ok(0.95)), ("rude".into(), Ok(0.2))]));
        let states: Vec<Json> = seen.lock().unwrap().iter().map(|r| r.2["state"].clone()).collect();
        assert_eq!(states, cut);

        // A piece nobody answered leaves the question open, even after a yes.
        let (url, _) = server(vec![(200, answers(0.99, 0.2), 0), (401, "no".into(), 0)]);
        let got = Decisions::new(&url, "m").max_state_chars(16).ask(&long, &questions());
        assert!(got["pricing"].is_err());
    }

    /// Against a real endpoint:
    /// `SENSYS_DECISIONS_URL=... SENSYS_DECISIONS_MODEL=... [SENSYS_DECISIONS_PATH=...] [SENSYS_DECISIONS_KEY=...]
    ///  cargo test -- --ignored --nocapture a_real_endpoint`
    #[test]
    #[ignore]
    fn a_real_endpoint() {
        let var = |name: &str| std::env::var(name).ok();
        let url = var("SENSYS_DECISIONS_URL").expect("SENSYS_DECISIONS_URL");
        let mut model = Decisions::new(&url, &var("SENSYS_DECISIONS_MODEL").expect("SENSYS_DECISIONS_MODEL"));
        if let Some(path) = var("SENSYS_DECISIONS_PATH") {
            model = model.path(&path);
        }
        if let Some(key) = var("SENSYS_DECISIONS_KEY") {
            model = model.api_key(&key);
        }
        let question = vec![Question {
            name: "credential".into(),
            question: "Does this contain a credential or API key?".into(),
            system: None,
        }];
        let yes = model.ask("export API_KEY=sk-abcdefghij0123456789", &question);
        let no = model.ask("lunch is at one", &question);
        println!("yes: {yes:?}\nno: {no:?}");
        assert!(yes["credential"].clone().unwrap() > no["credential"].clone().unwrap());
    }
}
