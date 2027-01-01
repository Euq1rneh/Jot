// jot.json: between Lua values and JSON text, as vim.json does it in Neovim. Lua has one kind of table and no null, so
//
//   null           is jot.json.null: nil would leave a hole in a list and remove a name
//   an empty table is a list. An empty object is a table with the metatable `empty`, which jot.json.empty_dict() gives

use std::collections::BTreeMap;

use mlua::{Lua, Result, Table, Value};
use serde_json::Value as Json;

const MAX_DEPTH: usize = 127;           // what serde_json reads. It also stops a table that is in itself

// the functions that the prelude puts into `jot.json`. What can go wrong comes back as a second value.
pub fn table(lua: &Lua) -> Result<Table> {
	let json = lua.create_table()?;
	let empty = lua.create_table()?;
	json.set("null", Value::NULL)?;
	let mt = empty.clone();
	json.set("encode", lua.create_function(move |_, v: Value| {
		Ok(match to_json(&v, &mt, 0) {
			Ok(v) => (Some(v.to_string()), None),
			Err(e) => (None, Some(e)),
		})
	})?)?;
	let mt = empty.clone();
	json.set("decode", lua.create_function(move |lua, text: mlua::LuaString| {
		Ok(match serde_json::from_slice(&text.as_bytes()) {
			Ok(v) => (to_lua(lua, &v, &mt)?, None),
			Err(e) => (Value::Nil, Some(e.to_string())),
		})
	})?)?;
	json.set("empty_dict", lua.create_function(move |lua, ()| empty_dict(lua, &empty))?)?;
	Ok(json)
}

fn empty_dict(lua: &Lua, empty: &Table) -> Result<Table> {
	let t = lua.create_table()?;
	t.set_metatable(Some(empty.clone()))?;
	Ok(t)
}

fn to_lua(lua: &Lua, v: &Json, empty: &Table) -> Result<Value> {
	Ok(match v {
		Json::Null => Value::NULL,
		Json::Bool(b) => Value::Boolean(*b),
		Json::Number(n) => n.as_i64().map_or_else(|| Value::Number(n.as_f64().unwrap_or(f64::NAN)), Value::Integer),
		Json::String(s) => Value::String(lua.create_string(s)?),
		Json::Array(list) => {
			let t = lua.create_table_with_capacity(list.len(), 0)?;
			for (i, v) in list.iter().enumerate() {
				t.raw_set(i + 1, to_lua(lua, v, empty)?)?;
			}
			Value::Table(t)
		}
		Json::Object(names) => {
			let t = empty_dict(lua, empty)?;
			for (k, v) in names {
				t.raw_set(k.as_str(), to_lua(lua, v, empty)?)?;
			}
			Value::Table(t)
		}
	})
}

fn to_json(v: &Value, empty: &Table, depth: usize) -> std::result::Result<Json, String> {
	Ok(match v {
		Value::Boolean(b) => Json::from(*b),
		Value::Integer(n) => Json::from(*n),
		// 4 / 2 is 2.0 in Lua, and a program that wants a whole number may refuse that
		Value::Number(n) if n.fract() == 0.0 && n.abs() < 1e15 => Json::from(*n as i64),
		Value::Number(n) if n.is_finite() => Json::from(*n),
		Value::Number(n) => return Err(format!("JSON has no number {n}")),
		Value::String(s) => Json::from(&*s.to_str().map_err(|_| "a text is not UTF-8")?),
		Value::Table(_) if depth == MAX_DEPTH => return Err(format!("the table is more than {MAX_DEPTH} levels deep, or is inside itself")),
		Value::Table(t) => table_to_json(t, empty, depth + 1)?,
		v if v.is_null() => Json::Null,
		v => return Err(format!("a {} cannot be JSON", v.type_name())),
	})
}

// A list when all keys are whole numbers from 1 up, with null in its holes, and an object with sorted names when not.
// A list that is nearly all holes is an error: { [1000000] = true } would become a million items.
fn table_to_json(t: &Table, empty: &Table, depth: usize) -> std::result::Result<Json, String> {
	let pairs: Vec<(Value, Value)> = t.pairs().collect::<Result<_>>().map_err(|e| e.to_string())?;
	if pairs.is_empty() && t.metatable().as_ref() == Some(empty) {
		return Ok(Json::Object(Default::default()));
	}
	let places: Option<Vec<i64>> = pairs.iter().map(|(k, _)| k.as_integer().filter(|k| *k >= 1)).collect();
	if let Some(places) = places {
		let len = places.iter().max().map_or(0, |n| *n as usize);
		if len > 10 && len > pairs.len() * 2 {
			return Err("a list has too many holes".to_owned());
		}
		let mut list = vec![Json::Null; len];
		for (i, (_, v)) in places.iter().zip(&pairs) {
			list[*i as usize - 1] = to_json(v, empty, depth)?;
		}
		return Ok(Json::Array(list));
	}
	let mut names = BTreeMap::new();
	for (k, v) in &pairs {
		let name = match k {
			Value::String(s) => s.to_str().map_err(|_| "a name is not UTF-8")?.to_owned(),
			Value::Integer(n) => n.to_string(),
			Value::Number(n) => n.to_string(),
			k => return Err(format!("a {} cannot be a name in JSON", k.type_name())),
		};
		names.insert(name, to_json(v, empty, depth)?);
	}
	Ok(Json::Object(names.into_iter().collect()))
}
