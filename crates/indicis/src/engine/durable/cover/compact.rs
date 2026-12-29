//! ICOV0002. Key references always point directly to the first label in a
//! sorted run. Projection cells follow the trusted specification's field order.
use super::{Error, Key, Map, Value};
use std::io::Read;

pub(super) const MAGIC: &[u8] = b"ICOV0002";

fn number<const N: usize>(data: &mut &[u8]) -> Result<[u8; N], Error> {
    let mut bytes = [0; N];
    data.read_exact(&mut bytes).map_err(|_| Error::Invalid)?;
    Ok(bytes)
}

fn put(out: &mut Vec<u8>, n: usize) -> Result<(), Error> {
    out.extend(u32::try_from(n).map_err(|_| Error::Limit)?.to_le_bytes());
    Ok(())
}

fn take<'a>(data: &mut &'a [u8]) -> Result<&'a [u8], Error> {
    let n = u32::from_le_bytes(number(data)?) as usize;
    let (v, rest) = data.split_at_checked(n).ok_or(Error::Invalid)?;
    *data = rest;
    Ok(v)
}

fn text(data: &[u8]) -> Result<String, Error> {
    std::str::from_utf8(data)
        .map(str::to_owned)
        .map_err(|_| Error::Invalid)
}

#[derive(Default)]
pub(super) struct Labels(Option<(u64, String)>);
impl Labels {
    pub(super) fn encode(&mut self, pos: u64, key: &Key) -> Result<Vec<u8>, Error> {
        let mut out = Vec::new();
        if let Some((start, label)) = &self.0
            && label == &key.0
        {
            out.extend(u32::MAX.to_le_bytes());
            out.extend(start.to_le_bytes());
        } else {
            put(&mut out, key.0.len())?;
            out.extend(key.0.as_bytes());
            self.0 = Some((pos, key.0.clone()));
        }
        out.extend(key.1.to_le_bytes());
        put(&mut out, key.2.len())?;
        out.extend(key.2.as_bytes());
        out.extend(key.3.as_bytes());
        Ok(out)
    }
    pub(super) fn decode(
        &mut self,
        pos: u64,
        mut data: &[u8],
        file: &std::fs::File,
        limit: Option<u64>,
    ) -> Result<Key, Error> {
        let label = if data.starts_with(&u32::MAX.to_le_bytes()) {
            data = &data[4..];
            let start = u64::from_le_bytes(number(&mut data)?);
            if start >= pos {
                return Err(Error::Invalid);
            }
            if self.0.as_ref().is_none_or(|(at, _)| *at != start) {
                let mut size = [0; 4];
                super::pack::read(file, start, &mut size)?;
                let n = u32::from_le_bytes(size);
                if n > 64 << 20 || u64::from(n) + 4 > pos - start {
                    return Err(Error::Invalid);
                }
                if limit.is_some_and(|max| u64::from(n) > max) {
                    return Err(Error::Limit);
                }
                let mut label = vec![0; n as usize];
                super::pack::read(file, start + 4, &mut label)?;
                self.0 = Some((start, text(&label)?));
            }
            self.0.as_ref().ok_or(Error::Invalid)?.1.clone()
        } else {
            let s = text(take(&mut data)?)?;
            self.0 = Some((pos, s.clone()));
            s
        };
        let order = i64::from_le_bytes(number(&mut data)?);
        let ns = text(take(&mut data)?)?;
        Ok((label, order, ns, text(data)?))
    }
}

pub(super) fn encode(value: &str, names: &[String], label: &str) -> Result<Vec<u8>, Error> {
    let fields: Map<String, Value> = serde_json::from_str(value).map_err(|_| Error::Invalid)?;
    let mut out = Vec::new();
    // Charge the same logical projection bytes as the original JSON reader.
    put(&mut out, value.len())?;
    let mut written = 0;
    for name in names {
        let Some(v) = fields.get(name) else {
            out.push(0);
            continue;
        };
        written += 1;
        match v {
            Value::Text(s) if s == label => out.push(1),
            Value::Text(s) => {
                out.push(2);
                put(&mut out, s.len())?;
                out.extend(s.as_bytes());
            }
            _ => {
                out.push(3);
                let bytes = serde_json::to_vec(v).map_err(|_| Error::Invalid)?;
                put(&mut out, bytes.len())?;
                out.extend(bytes);
            }
        }
    }
    if written != fields.len() {
        return Err(Error::Invalid);
    }
    Ok(out)
}

pub(super) fn decode(
    mut data: &[u8],
    names: &[String],
    label: &str,
    budget: &mut usize,
) -> Result<Map<String, Value>, Error> {
    let original = u32::from_le_bytes(number(&mut data)?) as usize;
    *budget = budget.checked_sub(original).ok_or(Error::Limit)?;
    let mut fields = Map::new();
    for name in names {
        let value = match number::<1>(&mut data)?[0] {
            0 => continue,
            1 => Value::Text(label.to_owned()),
            2 => Value::Text(text(take(&mut data)?)?),
            3 => serde_json::from_slice(take(&mut data)?).map_err(|_| Error::Invalid)?,
            _ => return Err(Error::Invalid),
        };
        fields.insert(name.clone(), value);
    }
    if !data.is_empty() {
        return Err(Error::Invalid);
    }
    Ok(fields)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projection_preserves_null_missing_and_budget() -> Result<(), Error> {
        let names = ["a", "b", "c", "d", "e", "f", "g"].map(str::to_owned);
        let input =
            r#"{"a":null,"c":"same","d":"雪","e":[1,2],"f":["a"],"g":-9223372036854775808}"#;
        let bytes = encode(input, &names, "same")?;
        let mut budget = input.len();
        let got = decode(&bytes, &names, "same", &mut budget)?;
        assert_eq!(budget, 0);
        assert_eq!(serde_json::to_string(&got).expect("json"), input);
        assert!(matches!(
            decode(&bytes, &names, "same", &mut (input.len() - 1)),
            Err(Error::Limit)
        ));
        for end in 0..bytes.len() {
            assert!(matches!(
                decode(&bytes[..end], &names, "same", &mut input.len()),
                Err(Error::Invalid)
            ));
        }
        let mut bad = bytes;
        bad[4] = 255;
        assert!(matches!(
            decode(&bad, &names, "same", &mut input.len()),
            Err(Error::Invalid)
        ));
        Ok(())
    }
}
