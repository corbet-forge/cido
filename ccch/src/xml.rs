//! The few S3 XML documents the edge reads and writes.

use anyhow::{Result, anyhow};
use quick_xml::Reader;
use quick_xml::escape::resolve_predefined_entity;
use quick_xml::events::Event;
use std::collections::HashMap;

pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

pub fn error(code: &str, message: &str, resource: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Error><Code>{}</Code><Message>{}</Message><Resource>{}</Resource></Error>",
        escape(code),
        escape(message),
        escape(resource)
    )
}

pub fn location(region: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<LocationConstraint xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">{}</LocationConstraint>",
        escape(region)
    )
}

pub fn initiate_multipart(bucket: &str, key: &str, upload_id: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<InitiateMultipartUploadResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><Bucket>{}</Bucket><Key>{}</Key><UploadId>{}</UploadId></InitiateMultipartUploadResult>",
        escape(bucket),
        escape(key),
        escape(upload_id)
    )
}

pub fn complete_multipart(bucket: &str, key: &str, etag: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<CompleteMultipartUploadResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><Bucket>{}</Bucket><Key>{}</Key><ETag>&quot;{}&quot;</ETag></CompleteMultipartUploadResult>",
        escape(bucket),
        escape(key),
        escape(etag)
    )
}

/// The text that one event of the reader stands for, if it stands for any.
///
/// The reader hands over `a &amp; b` as three events: the text `a `, the reference `amp` and the text ` b`.
/// Whoever leaves the reference out loses a character of an object's name without any error, and the reader must
/// not trim (`trim_text`): it would take the spaces beside the `&` as well. So the callers put the pieces together
/// and trim the whole.
fn piece(event: &Event<'_>) -> Result<Option<String>> {
    match event {
        Event::Text(t) => Ok(Some(
            t.decode().map_err(|e| anyhow!("XML: {e}"))?.into_owned(),
        )),
        Event::GeneralRef(r) => {
            if let Some(c) = r.resolve_char_ref().map_err(|e| anyhow!("XML: {e}"))? {
                return Ok(Some(c.to_string()));
            }
            let name = r.decode().map_err(|e| anyhow!("XML: {e}"))?;
            match resolve_predefined_entity(&name) {
                Some(text) => Ok(Some(text.to_string())),
                None => Err(anyhow!("XML: unknown entity &{name};")),
            }
        }
        _ => Ok(None),
    }
}

/// Every occurrence of `record` as a map of its direct child elements' text.
pub fn records(xml: &str, record: &str) -> Result<Vec<HashMap<String, String>>> {
    let mut reader = Reader::from_str(xml);
    let mut out = Vec::new();
    let mut current: Option<HashMap<String, String>> = None;
    let mut depth_in_record = 0usize;
    let mut field: Option<String> = None;
    let mut text = String::new();
    loop {
        match reader.read_event().map_err(|e| anyhow!("XML: {e}"))? {
            Event::Start(e) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                if current.is_some() {
                    depth_in_record += 1;
                    if depth_in_record == 1 {
                        field = Some(name);
                        text.clear();
                    }
                } else if name == record {
                    current = Some(HashMap::new());
                    depth_in_record = 0;
                }
            }
            Event::Empty(e) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                if let Some(cur) = current.as_mut()
                    && depth_in_record == 0
                {
                    cur.insert(name, String::new());
                }
            }
            event @ (Event::Text(_) | Event::GeneralRef(_)) => {
                if field.is_some()
                    && depth_in_record == 1
                    && let Some(more) = piece(&event)?
                {
                    text.push_str(&more);
                }
            }
            Event::End(e) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                if current.is_some() {
                    if depth_in_record == 0 && name == record {
                        out.push(current.take().unwrap_or_default());
                    } else {
                        depth_in_record = depth_in_record.saturating_sub(1);
                        if depth_in_record == 0
                            && let (Some(cur), Some(f)) = (current.as_mut(), field.take())
                            && !text.trim().is_empty()
                        {
                            cur.entry(f).or_default().push_str(text.trim());
                        }
                    }
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(out)
}

/// The text of the first element called `tag` anywhere in the document.
pub fn first_text(xml: &str, tag: &str) -> Result<Option<String>> {
    let mut reader = Reader::from_str(xml);
    let mut inside = false;
    let mut text = String::new();
    loop {
        match reader.read_event().map_err(|e| anyhow!("XML: {e}"))? {
            Event::Start(e) if e.local_name().as_ref() == tag.as_bytes() => {
                inside = true;
            }
            event @ (Event::Text(_) | Event::GeneralRef(_)) if inside => {
                if let Some(more) = piece(&event)? {
                    text.push_str(&more);
                }
            }
            Event::End(e) if inside && e.local_name().as_ref() == tag.as_bytes() => {
                return Ok(Some(text.trim().to_string()));
            }
            Event::Empty(e) if e.local_name().as_ref() == tag.as_bytes() => {
                return Ok(Some(String::new()));
            }
            Event::Eof => return Ok(None),
            _ => {}
        }
    }
}

/// The parts of a CompleteMultipartUpload request: (part number, ETag without quotes).
pub fn parse_complete_parts(xml: &str) -> Result<Vec<(u32, String)>> {
    let mut parts = Vec::new();
    for r in records(xml, "Part")? {
        let n: u32 = r
            .get("PartNumber")
            .ok_or_else(|| anyhow!("Part without PartNumber"))?
            .trim()
            .parse()?;
        let etag = r
            .get("ETag")
            .map(|e| e.trim().trim_matches('"').to_string())
            .unwrap_or_default();
        parts.push((n, etag));
    }
    Ok(parts)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteError {
    pub key: String,
    pub code: String,
    pub message: String,
}

/// Per-key `<Error>` entries from an S3 DeleteObjects answer.
pub fn parse_delete_errors(xml: &str) -> Result<Vec<DeleteError>> {
    let mut out = Vec::new();
    for r in records(xml, "Error")? {
        if let Some(key) = r.get("Key").cloned() {
            out.push(DeleteError {
                key,
                code: r.get("Code").cloned().unwrap_or_default(),
                message: r.get("Message").cloned().unwrap_or_default(),
            });
        }
    }
    Ok(out)
}

pub fn delete_objects_body(keys: &[String]) -> String {
    let mut s =
        String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Delete><Quiet>true</Quiet>");
    for k in keys {
        s.push_str("<Object><Key>");
        s.push_str(&escape(k));
        s.push_str("</Key></Object>");
    }
    s.push_str("</Delete>");
    s
}

pub fn complete_multipart_body(etags: &[String]) -> String {
    let mut s = String::from("<CompleteMultipartUpload>");
    for (i, e) in etags.iter().enumerate() {
        s.push_str(&format!(
            "<Part><PartNumber>{}</PartNumber><ETag>\"{}\"</ETag></Part>",
            i + 1,
            escape(e)
        ));
    }
    s.push_str("</CompleteMultipartUpload>");
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_records() {
        let xml = r#"<?xml version="1.0"?><ListBucketResult><IsTruncated>true</IsTruncated><Contents><Key>a/b&amp;c</Key><LastModified>2026-11-20T10:00:00.000Z</LastModified><Size>12</Size><Owner><ID>x</ID></Owner></Contents><Contents><Key>d</Key><Size>3</Size></Contents><NextContinuationToken>tok</NextContinuationToken></ListBucketResult>"#;
        let r = records(xml, "Contents").unwrap();
        assert_eq!(r.len(), 2);
        assert_eq!(r[0]["Key"], "a/b&c");
        assert_eq!(r[0]["Size"], "12");
        assert!(!r[0].contains_key("ID"));
        assert_eq!(
            first_text(xml, "NextContinuationToken").unwrap().as_deref(),
            Some("tok")
        );
        assert_eq!(
            first_text(xml, "IsTruncated").unwrap().as_deref(),
            Some("true")
        );
    }

    #[test]
    fn a_name_keeps_every_character_around_a_reference() {
        let xml = "<L>\n  <Contents>\n    <Key> a &amp; b&#x20;&lt;c&gt; &#228;&quot; </Key>\n    <Owner>\n      <ID>x</ID>\n    </Owner>\n    <Size></Size>\n  </Contents>\n</L>";
        let r = records(xml, "Contents").unwrap();
        assert_eq!(r[0]["Key"], "a & b <c> \u{e4}\"");
        // what holds only other elements, or nothing, is no field with a text
        assert!(!r[0].contains_key("Owner") && !r[0].contains_key("Size"));
        assert_eq!(
            first_text(xml, "Key").unwrap().as_deref(),
            Some("a & b <c> \u{e4}\"")
        );
        // an entity nobody knows is an error, never a shorter name
        assert!(records("<C><Key>a&nope;b</Key></C>", "C").is_err());
        assert!(first_text("<C><Key>a&nope;b</Key></C>", "Key").is_err());
        // what this program writes it reads back
        let keys = ["x & y".to_string(), "it's <\"q\">".to_string()];
        let back: Vec<String> = records(&delete_objects_body(&keys), "Object")
            .unwrap()
            .into_iter()
            .map(|r| r["Key"].clone())
            .collect();
        assert_eq!(back, keys);
    }

    #[test]
    fn complete_parts() {
        let xml = r#"<CompleteMultipartUpload><Part><PartNumber>2</PartNumber><ETag>"b"</ETag></Part><Part><PartNumber>1</PartNumber><ETag>"a"</ETag></Part></CompleteMultipartUpload>"#;
        assert_eq!(
            parse_complete_parts(xml).unwrap(),
            vec![(2, "b".to_string()), (1, "a".to_string())]
        );
    }

    #[test]
    fn escapes_error() {
        assert!(error("NoSuchKey", "a<b", "/x&y").contains("a&lt;b"));
    }

    #[test]
    fn parses_delete_errors() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<DeleteResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
  <Deleted><Key>ok.bin</Key></Deleted>
  <Error><Key>a/b&amp;c</Key><Code>AccessDenied</Code><Message>denied</Message></Error>
</DeleteResult>"#;
        let errs = parse_delete_errors(xml).unwrap();
        assert_eq!(
            errs,
            vec![DeleteError {
                key: "a/b&c".into(),
                code: "AccessDenied".into(),
                message: "denied".into(),
            }]
        );
    }
}
