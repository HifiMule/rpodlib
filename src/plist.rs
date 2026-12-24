// SPDX-License-Identifier: LGPL-2.1-or-later
//
// Copyright (C) 2026 rpodlib contributors.
// Ported from the gtkpod libgpod library (LGPL-2.1-or-later).
//
// This file is free software; you can redistribute it and/or modify it
// under the terms of the GNU Lesser General Public License as published
// by the Free Software Foundation; either version 2.1 of the License,
// or (at your option) any later version.
//
// This file is distributed in the hope that it will be useful, but
// WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the GNU
// Lesser General Public License for more details.
//
// You should have received a copy of the GNU Lesser General Public
// License along with this code; if not, see <https://www.gnu.org/licenses/>.

use std::collections::BTreeMap;

use crate::{Error, ErrorKind, Result};

/// A subset of Apple's XML property-list value model used by libgpod.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Dictionary(BTreeMap<String, Value>),
    Array(Vec<Value>),
    String(String),
    Integer(i64),
    Real(f64),
    Boolean(bool),
    Data(Vec<u8>),
}

/// Parse an XML plist document into a typed value tree.
///
/// This intentionally mirrors the libgpod parser's supported plist types:
/// `dict`, `array`, `string`, `integer`, `real`, booleans, and base64 `data`.
/// Date values are not part of the original supported surface.
pub fn parse_xml(input: &str) -> Result<Value> {
    Parser::new(input).parse_plist()
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Event {
    Start(String),
    End(String),
    Empty(String),
    Text(String),
}

struct Parser<'a> {
    input: &'a str,
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(input: &'a str) -> Self {
        Self { input, pos: 0 }
    }

    fn parse_plist(mut self) -> Result<Value> {
        let root = self
            .next_significant_event()?
            .ok_or_else(|| Error::parse(ErrorKind::Plist, "empty XML document"))?;

        match root {
            Event::Start(name) if name == "plist" => self.parse_plist_body(),
            Event::Empty(name) if name == "plist" => {
                Err(Error::parse(ErrorKind::Plist, "empty XML document"))
            }
            Event::Start(name) | Event::Empty(name) => Err(Error::parse(
                ErrorKind::Plist,
                format!("XML document does not seem to be a plist document: <{name}>"),
            )),
            Event::End(name) => Err(Error::parse(
                ErrorKind::Plist,
                format!("unexpected closing tag before plist body: </{name}>"),
            )),
            Event::Text(_) => Err(Error::parse(
                ErrorKind::Plist,
                "XML document does not begin with a plist element",
            )),
        }
    }

    fn parse_plist_body(&mut self) -> Result<Value> {
        loop {
            let event = self
                .next_event()?
                .ok_or_else(|| Error::parse(ErrorKind::Plist, "empty XML document"))?;
            match event {
                Event::Text(text) if text.trim().is_empty() => {}
                Event::Text(_) => {}
                Event::End(name) if name == "plist" => {
                    return Err(Error::parse(ErrorKind::Plist, "empty XML document"));
                }
                event if is_value_event(&event) => return self.parse_value(event),
                Event::Start(name) => self.skip_element(&name)?,
                Event::Empty(_) => {}
                Event::End(name) => {
                    return Err(Error::parse(
                        ErrorKind::Plist,
                        format!("unexpected closing tag in plist body: </{name}>"),
                    ));
                }
            }
        }
    }

    fn parse_value(&mut self, event: Event) -> Result<Value> {
        match event {
            Event::Start(name) => match name.as_str() {
                "dict" => self.parse_dict(),
                "array" => self.parse_array(),
                "string" => Ok(Value::String(self.text_until_end("string")?)),
                "integer" => {
                    let text = self.text_until_end("integer")?;
                    Ok(Value::Integer(parse_integer(&text)?))
                }
                "real" => {
                    let text = self.text_until_end("real")?;
                    Ok(Value::Real(text.trim().parse::<f64>().map_err(|_| {
                        Error::parse(ErrorKind::Plist, format!("invalid real value: {text}"))
                    })?))
                }
                "true" => {
                    self.skip_element("true")?;
                    Ok(Value::Boolean(true))
                }
                "false" => {
                    self.skip_element("false")?;
                    Ok(Value::Boolean(false))
                }
                "data" => {
                    let text = self.text_until_end("data")?;
                    Ok(Value::Data(decode_base64(&text)?))
                }
                _ => Err(Error::parse(
                    ErrorKind::Plist,
                    format!("unsupported plist node: <{name}>"),
                )),
            },
            Event::Empty(name) => match name.as_str() {
                "dict" => Ok(Value::Dictionary(BTreeMap::new())),
                "array" => Ok(Value::Array(Vec::new())),
                "string" => Ok(Value::String(String::new())),
                "integer" => Err(Error::parse(ErrorKind::Plist, "invalid integer value: ")),
                "real" => Err(Error::parse(ErrorKind::Plist, "invalid real value: ")),
                "true" => Ok(Value::Boolean(true)),
                "false" => Ok(Value::Boolean(false)),
                "data" => Ok(Value::Data(Vec::new())),
                _ => Err(Error::parse(
                    ErrorKind::Plist,
                    format!("unsupported plist node: <{name}/>"),
                )),
            },
            Event::End(name) => Err(Error::parse(
                ErrorKind::Plist,
                format!("unexpected closing tag while parsing value: </{name}>"),
            )),
            Event::Text(text) => Err(Error::parse(
                ErrorKind::Plist,
                format!("unexpected text while parsing value: {text:?}"),
            )),
        }
    }

    fn parse_dict(&mut self) -> Result<Value> {
        let mut dict = BTreeMap::new();

        loop {
            let event = self
                .next_event()?
                .ok_or_else(|| Error::parse(ErrorKind::Plist, "dict ended before </dict>"))?;
            match event {
                Event::Text(text) if text.trim().is_empty() => {}
                Event::Text(_) => {}
                Event::End(name) if name == "dict" => return Ok(Value::Dictionary(dict)),
                Event::End(name) => {
                    return Err(Error::parse(
                        ErrorKind::Plist,
                        format!("unexpected </{name}> inside <dict>"),
                    ));
                }
                Event::Start(name) if name == "key" => {
                    let key = self.text_until_end("key")?;
                    if let Some(value) = self.next_dict_value()? {
                        dict.insert(key, value);
                    }
                }
                Event::Empty(name) if name == "key" => {
                    if let Some(value) = self.next_dict_value()? {
                        dict.insert(String::new(), value);
                    }
                }
                Event::Start(name) => self.skip_element(&name)?,
                Event::Empty(_) => {}
            }
        }
    }

    fn next_dict_value(&mut self) -> Result<Option<Value>> {
        loop {
            let event = self.next_event()?.ok_or_else(|| {
                Error::parse(ErrorKind::Plist, "<key> with no corresponding value node")
            })?;
            match event {
                Event::Text(text) if text.trim().is_empty() => {}
                Event::Text(_) => {}
                Event::End(name) => {
                    return Err(Error::parse(
                        ErrorKind::Plist,
                        format!("<key> with no corresponding value before </{name}>"),
                    ));
                }
                event if is_value_event(&event) => return self.parse_value(event).map(Some),
                Event::Start(name) => {
                    self.skip_element(&name)?;
                    return Ok(None);
                }
                Event::Empty(_) => return Ok(None),
            }
        }
    }

    fn parse_array(&mut self) -> Result<Value> {
        let mut values = Vec::new();

        loop {
            let event = self
                .next_event()?
                .ok_or_else(|| Error::parse(ErrorKind::Plist, "array ended before </array>"))?;
            match event {
                Event::Text(_) => {}
                Event::End(name) if name == "array" => return Ok(Value::Array(values)),
                Event::End(name) => {
                    return Err(Error::parse(
                        ErrorKind::Plist,
                        format!("unexpected </{name}> inside <array>"),
                    ));
                }
                event if is_value_event(&event) => values.push(self.parse_value(event)?),
                Event::Start(name) => self.skip_element(&name)?,
                Event::Empty(_) => {}
            }
        }
    }

    fn text_until_end(&mut self, expected_end: &str) -> Result<String> {
        let mut text = String::new();

        loop {
            let event = self.next_event()?.ok_or_else(|| {
                Error::parse(
                    ErrorKind::Xml,
                    format!("missing closing tag </{expected_end}>"),
                )
            })?;
            match event {
                Event::Text(chunk) => text.push_str(&chunk),
                Event::End(name) if name == expected_end => return Ok(text),
                Event::End(name) => {
                    return Err(Error::parse(
                        ErrorKind::Xml,
                        format!("expected </{expected_end}>, found </{name}>"),
                    ));
                }
                Event::Start(name) => {
                    return Err(Error::parse(
                        ErrorKind::Xml,
                        format!("nested <{name}> inside <{expected_end}> is not supported"),
                    ));
                }
                Event::Empty(name) => {
                    return Err(Error::parse(
                        ErrorKind::Xml,
                        format!("nested <{name}/> inside <{expected_end}> is not supported"),
                    ));
                }
            }
        }
    }

    fn skip_element(&mut self, name: &str) -> Result<()> {
        let mut depth = 1usize;

        while depth > 0 {
            let event = self.next_event()?.ok_or_else(|| {
                Error::parse(ErrorKind::Xml, format!("missing closing tag </{name}>"))
            })?;
            match event {
                Event::Start(_) => depth += 1,
                Event::End(_) => depth -= 1,
                Event::Empty(_) | Event::Text(_) => {}
            }
        }
        Ok(())
    }

    fn next_significant_event(&mut self) -> Result<Option<Event>> {
        loop {
            match self.next_event()? {
                Some(Event::Text(text)) if text.trim().is_empty() => {}
                other => return Ok(other),
            }
        }
    }

    fn next_event(&mut self) -> Result<Option<Event>> {
        loop {
            if self.pos >= self.input.len() {
                return Ok(None);
            }

            if !self.input[self.pos..].starts_with('<') {
                let remaining = &self.input[self.pos..];
                let next_tag = remaining.find('<').unwrap_or(remaining.len());
                self.pos += next_tag;
                return Ok(Some(Event::Text(decode_xml_text(&remaining[..next_tag])?)));
            }

            if self.input[self.pos..].starts_with("<!--") {
                self.skip_until("-->", 4)?;
                continue;
            }
            if self.input[self.pos..].starts_with("<![CDATA[") {
                let start = self.pos + 9;
                let end = self.input[start..]
                    .find("]]>")
                    .ok_or_else(|| Error::parse(ErrorKind::Xml, "unterminated CDATA"))?
                    + start;
                self.pos = end + 3;
                return Ok(Some(Event::Text(self.input[start..end].to_string())));
            }
            if self.input[self.pos..].starts_with("<?") {
                self.skip_until("?>", 2)?;
                continue;
            }
            if self.input[self.pos..].starts_with("<!") {
                self.skip_until(">", 2)?;
                continue;
            }

            return self.read_tag();
        }
    }

    fn read_tag(&mut self) -> Result<Option<Event>> {
        let tag_start = self.pos + 1;
        let tag_end = self.input[tag_start..]
            .find('>')
            .ok_or_else(|| Error::parse(ErrorKind::Xml, "unterminated XML tag"))?
            + tag_start;
        let raw = &self.input[tag_start..tag_end];
        self.pos = tag_end + 1;

        let trimmed = raw.trim();
        if let Some(stripped) = trimmed.strip_prefix('/') {
            let name = tag_name(stripped)?;
            return Ok(Some(Event::End(name.to_string())));
        }

        let self_closing = trimmed.ends_with('/');
        let body = if self_closing {
            trimmed[..trimmed.len() - 1].trim_end()
        } else {
            trimmed
        };
        let name = tag_name(body)?;

        if self_closing {
            Ok(Some(Event::Empty(name.to_string())))
        } else {
            Ok(Some(Event::Start(name.to_string())))
        }
    }

    fn skip_until(&mut self, needle: &str, prefix_len: usize) -> Result<()> {
        let start = self.pos + prefix_len;
        let end = self.input[start..].find(needle).ok_or_else(|| {
            Error::parse(ErrorKind::Xml, format!("unterminated XML section {needle}"))
        })? + start;
        self.pos = end + needle.len();
        Ok(())
    }
}

fn is_value_event(event: &Event) -> bool {
    let name = match event {
        Event::Start(name) | Event::Empty(name) => name.as_str(),
        Event::End(_) | Event::Text(_) => return false,
    };
    matches!(
        name,
        "dict" | "array" | "string" | "integer" | "real" | "true" | "false" | "data"
    )
}

fn tag_name(raw: &str) -> Result<&str> {
    let name = raw
        .split(|ch: char| ch.is_whitespace() || ch == '/')
        .next()
        .unwrap_or_default();
    if name.is_empty() {
        Err(Error::parse(ErrorKind::Xml, "XML tag has no name"))
    } else {
        Ok(name)
    }
}

fn parse_integer(text: &str) -> Result<i64> {
    let text = text.trim();
    if text.is_empty() {
        return Err(Error::parse(ErrorKind::Plist, "invalid integer value: "));
    }

    let (sign, digits) = if let Some(rest) = text.strip_prefix('-') {
        (-1i64, rest)
    } else if let Some(rest) = text.strip_prefix('+') {
        (1i64, rest)
    } else {
        (1i64, text)
    };

    let (radix, digits) = if let Some(rest) = digits
        .strip_prefix("0x")
        .or_else(|| digits.strip_prefix("0X"))
    {
        (16, rest)
    } else {
        (10, digits)
    };

    let parsed = i64::from_str_radix(digits, radix)
        .map_err(|_| Error::parse(ErrorKind::Plist, format!("invalid integer value: {text}")))?;
    Ok(parsed * sign)
}

fn decode_base64(text: &str) -> Result<Vec<u8>> {
    let mut sextets = Vec::new();
    let mut padding = 0usize;

    for byte in text.bytes().filter(|byte| !byte.is_ascii_whitespace()) {
        match byte {
            b'A'..=b'Z' => sextets.push(byte - b'A'),
            b'a'..=b'z' => sextets.push(byte - b'a' + 26),
            b'0'..=b'9' => sextets.push(byte - b'0' + 52),
            b'+' => sextets.push(62),
            b'/' => sextets.push(63),
            b'=' => {
                sextets.push(0);
                padding += 1;
            }
            _ => {
                return Err(Error::parse(
                    ErrorKind::Plist,
                    format!("invalid base64 byte: {byte:#x}"),
                ));
            }
        }
    }

    if sextets.len() % 4 != 0 {
        return Err(Error::parse(ErrorKind::Plist, "invalid base64 length"));
    }

    let mut out = Vec::with_capacity(sextets.len() / 4 * 3);
    for chunk in sextets.chunks_exact(4) {
        out.push((chunk[0] << 2) | (chunk[1] >> 4));
        out.push((chunk[1] << 4) | (chunk[2] >> 2));
        out.push((chunk[2] << 6) | chunk[3]);
    }

    if padding > 2 {
        return Err(Error::parse(ErrorKind::Plist, "invalid base64 padding"));
    }
    for _ in 0..padding {
        out.pop();
    }

    Ok(out)
}

fn decode_xml_text(text: &str) -> Result<String> {
    if !text.contains('&') {
        return Ok(text.to_string());
    }

    let mut decoded = String::with_capacity(text.len());
    let mut rest = text;

    while let Some(idx) = rest.find('&') {
        decoded.push_str(&rest[..idx]);
        rest = &rest[idx + 1..];
        let semi = rest
            .find(';')
            .ok_or_else(|| Error::parse(ErrorKind::Xml, "unterminated XML entity"))?;
        let entity = &rest[..semi];
        rest = &rest[semi + 1..];

        match entity {
            "amp" => decoded.push('&'),
            "lt" => decoded.push('<'),
            "gt" => decoded.push('>'),
            "apos" => decoded.push('\''),
            "quot" => decoded.push('"'),
            entity if entity.starts_with("#x") || entity.starts_with("#X") => {
                let code = u32::from_str_radix(&entity[2..], 16).map_err(|_| {
                    Error::parse(ErrorKind::Xml, format!("invalid XML entity: &{entity};"))
                })?;
                decoded.push(char::from_u32(code).ok_or_else(|| {
                    Error::parse(ErrorKind::Xml, format!("invalid XML codepoint: {code}"))
                })?);
            }
            entity if entity.starts_with('#') => {
                let code = entity[1..].parse::<u32>().map_err(|_| {
                    Error::parse(ErrorKind::Xml, format!("invalid XML entity: &{entity};"))
                })?;
                decoded.push(char::from_u32(code).ok_or_else(|| {
                    Error::parse(ErrorKind::Xml, format!("invalid XML codepoint: {code}"))
                })?);
            }
            _ => {
                return Err(Error::parse(
                    ErrorKind::Xml,
                    format!("unsupported XML entity: &{entity};"),
                ));
            }
        }
    }

    decoded.push_str(rest);
    Ok(decoded)
}

#[cfg(test)]
mod tests {
    use super::{parse_xml, Value};

    #[test]
    fn parses_basic_plist_values() {
        let parsed = parse_xml(
            r#"<?xml version="1.0"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
  <dict>
    <key>Name</key><string>iPod &amp; Friends</string>
    <key>Count</key><integer>0x10</integer>
    <key>Scale</key><real>1.25</real>
    <key>Enabled</key><true/>
    <key>Payload</key><data>SGk=</data>
  </dict>
</plist>"#,
        )
        .expect("plist parses");

        let Value::Dictionary(dict) = parsed else {
            panic!("expected dictionary");
        };
        assert_eq!(dict["Name"], Value::String("iPod & Friends".to_string()));
        assert_eq!(dict["Count"], Value::Integer(16));
        assert_eq!(dict["Scale"], Value::Real(1.25));
        assert_eq!(dict["Enabled"], Value::Boolean(true));
        assert_eq!(dict["Payload"], Value::Data(b"Hi".to_vec()));
    }

    #[test]
    fn skips_legacy_key_nodes_inside_arrays() {
        let parsed = parse_xml(
            r#"<plist><array><key>LegacyIgnored</key><string>kept</string></array></plist>"#,
        )
        .expect("plist parses");

        assert_eq!(
            parsed,
            Value::Array(vec![Value::String("kept".to_string())])
        );
    }
}
