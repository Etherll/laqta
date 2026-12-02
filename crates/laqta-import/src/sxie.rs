//! `.sxie` image-effect packages: a zip whose `Config.json` is ShareX's `ImageEffectPreset`, next to the
//! image files some effects use. `import_sxie` extracts those, and `write_sxie` packs them.

use std::collections::HashMap;
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};

use laqta_domain::effects::{EffectItem, Preset};
use serde_json::{Map, Value};
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

use crate::backup::{basename, entry, entry_bytes};
use crate::json::{self, Object};
use crate::{ImportError, effects};

const PACKAGE: &str = "the .sxie package";

/// What ShareX extracts from a package (`FileHelpers.IsImageFile`), and no more of it than this.
const IMAGES: [&str; 10] = ["png", "jpg", "jpeg", "jpe", "jfif", "gif", "bmp", "tif", "tiff", "webp"];
const MOST_EXTRACTED: u64 = 100_000_000;
const TOO_LARGE: &str = "the images in the .sxie package are too large";

/// Reads a `.sxie` package, with the image files its effects use extracted to a folder in `assets`.
pub fn import_sxie(bytes: &[u8], assets: &Path) -> Result<Preset, ImportError> {
    let (mut preset, warnings, mut archive, config_size) = read(bytes)?;
    for warning in &warnings {
        tracing::warn!("{warning}");
    }
    let folder = assets.join(folder_name(&preset.name));
    // The file each image name was given, so two effects that use one image share it.
    let mut placed: HashMap<String, PathBuf> = HashMap::new();
    for path in preset.effects.iter_mut().filter_map(|item| effects::asset_path_mut(&mut item.effect)) {
        let name = basename(path).to_owned();
        if !is_image(&name) || name.contains(':') {
            continue;
        }
        // The cap counts the images only, not the Config.json that the same archive holds.
        let images = archive.decompressed_size().and_then(|size| size.checked_sub(config_size));
        if images.is_none_or(|size| size > u128::from(MOST_EXTRACTED)) {
            return Err(ImportError::Invalid(TOO_LARGE.to_owned()));
        }
        let key = name.to_ascii_lowercase();
        if let Some(to) = placed.get(&key) {
            *path = to.to_string_lossy().into_owned();
            continue;
        }
        let Some(image) = entry_bytes(&mut archive, &name, PACKAGE)? else {
            tracing::warn!(image = %name, "the image an effect uses is not in the .sxie package; its path is kept");
            continue;
        };
        let to = place_image(&folder, &name, &image)?;
        *path = to.to_string_lossy().into_owned();
        placed.insert(key, to);
    }
    Ok(preset)
}

/// Reads a `.sxie` package. Effects with no Laqta equivalent are reported with a `tracing` warning and
/// skipped; see `parse_sxie_with_warnings` for the list.
pub fn parse_sxie(bytes: &[u8]) -> Result<Preset, ImportError> {
    let (preset, warnings) = parse_sxie_with_warnings(bytes)?;
    for warning in &warnings {
        tracing::warn!("{warning}");
    }
    Ok(preset)
}

/// Reads a `.sxie` package and also returns what was skipped: effects with no Laqta equivalent, and
/// image files the effects use that sit inside the package (they are not extracted).
pub fn parse_sxie_with_warnings(bytes: &[u8]) -> Result<(Preset, Vec<String>), ImportError> {
    let (preset, mut warnings, archive, _) = read(bytes)?;
    let packaged: Vec<String> = archive.file_names().filter_map(|name| name.ok().map(|name| name.into_owned())).collect();
    for item in &preset.effects {
        if let Some(path) = effects::asset_path(&item.effect) {
            let wanted = basename(path);
            if packaged.iter().any(|name| basename(name).eq_ignore_ascii_case(wanted)) {
                warnings.push(format!("image file `{path}` is inside the .sxie package and was not extracted"));
            }
        }
    }
    Ok((preset, warnings))
}

type Archive<'a> = ZipArchive<Cursor<&'a [u8]>>;

fn read(bytes: &[u8]) -> Result<(Preset, Vec<String>, Archive<'_>, u128), ImportError> {
    let mut archive = ZipArchive::new(Cursor::new(bytes)).map_err(|source| ImportError::Zip { what: PACKAGE.to_owned(), source })?;
    let config = entry(&mut archive, "Config.json", PACKAGE)?
        .ok_or_else(|| ImportError::Invalid("the .sxie package has no Config.json".to_owned()))?;
    let value = json::parse_value("Config.json", &config)?;
    let mut warnings = Vec::new();
    let preset = preset_from_value(&value, &mut warnings)
        .ok_or_else(|| ImportError::Invalid("Config.json is not an image effect preset".to_owned()))?;
    // The text is the entry's bytes as they are, so its length is the entry's uncompressed size.
    Ok((preset, warnings, archive, config.len() as u128))
}

/// Writes a preset as a `.sxie` package. The image files its effects use that exist on disk are packed
/// in a folder named after the preset, and the effects point at them the way ShareX does. Effects that have
/// no confirmed ShareX class are refused, not written under a guessed name, because ShareX cannot load a
/// package with an unknown class.
pub fn write_sxie(preset: &Preset) -> Result<Vec<u8>, ImportError> {
    let folder = folder_name(&preset.name);
    let mut package = preset.clone();
    // Each packed image: the file it comes from, its name in the package, and its bytes.
    let mut images: Vec<(PathBuf, String, Vec<u8>)> = Vec::new();
    let mut total = 0;
    for item in &mut package.effects {
        let Some(path) = effects::asset_path_mut(&mut item.effect) else { continue };
        let source = PathBuf::from(path.as_str());
        if !is_image(basename(path.as_str())) || !source.is_file() {
            continue;
        }
        let index = match images.iter().position(|(known, _, _)| *known == source) {
            Some(index) => index,
            None => {
                total += std::fs::metadata(&source).map_or(0, |meta| meta.len());
                if total > MOST_EXTRACTED {
                    return Err(ImportError::Invalid(TOO_LARGE.to_owned()));
                }
                let bytes =
                    std::fs::read(&source).map_err(|error| ImportError::Io { what: source.display().to_string(), source: error })?;
                let name = unused_name(images.iter().map(|(_, name, _)| name.as_str()), basename(path.as_str()));
                images.push((source, name, bytes));
                images.len() - 1
            }
        };
        *path = format!("%ShareXImageEffects%\\{}", package_path(&folder, &images[index].1).replace('/', "\\"));
    }
    let config = serde_json::to_string_pretty(&preset_to_value(&package)?)
        .map_err(|source| ImportError::Json { file: "Config.json".to_owned(), source })?;
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    writer
        .start_file("Config.json", SimpleFileOptions::default())
        .map_err(|source| ImportError::Zip { what: PACKAGE.to_owned(), source })?;
    writer.write_all(config.as_bytes()).map_err(|source| ImportError::Io { what: PACKAGE.to_owned(), source })?;
    for (_, name, bytes) in &images {
        writer
            .start_file(package_path(&folder, name), SimpleFileOptions::default())
            .map_err(|source| ImportError::Zip { what: PACKAGE.to_owned(), source })?;
        writer.write_all(bytes).map_err(|source| ImportError::Io { what: PACKAGE.to_owned(), source })?;
    }
    let cursor = writer.finish().map_err(|source| ImportError::Zip { what: PACKAGE.to_owned(), source })?;
    Ok(cursor.into_inner())
}

/// The folder a package's images sit in, named after the preset: `Logo: ../mine` → `Logo_ ___mine`.
fn folder_name(preset: &str) -> String {
    let plain = |c: char| if c.is_alphanumeric() || matches!(c, ' ' | '-' | '_') { c } else { '_' };
    preset.chars().map(plain).collect::<String>().trim().to_owned()
}

/// An image's place in the package: `<folder>/<file>`, or just `<file>` when the preset name leaves no folder.
fn package_path(folder: &str, file: &str) -> String {
    if folder.is_empty() { file.to_owned() } else { format!("{folder}/{file}") }
}

/// Whether a file name has one of ShareX's image extensions.
fn is_image(file: &str) -> bool {
    Path::new(file).extension().is_some_and(|ext| IMAGES.iter().any(|image| ext.eq_ignore_ascii_case(image)))
}

/// `file`, or the first of `stem_2.ext`, `stem_3.ext`, … that no packed image has taken. Names are compared
/// without case, because `entry_bytes` finds an entry without regard to case.
fn unused_name<'a>(taken: impl Iterator<Item = &'a str>, file: &str) -> String {
    let taken: Vec<String> = taken.map(str::to_ascii_lowercase).collect();
    let mut number = 1;
    loop {
        let name = numbered(file, number);
        if !taken.contains(&name.to_ascii_lowercase()) {
            return name;
        }
        number += 1;
    }
}

/// `file` for the first number, then `stem_2.ext`, `stem_3.ext`, …
fn numbered(file: &str, number: u32) -> String {
    if number == 1 {
        return file.to_owned();
    }
    let path = Path::new(file);
    let stem = path.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = path.extension().map(|ext| format!(".{}", ext.to_string_lossy())).unwrap_or_default();
    format!("{stem}_{number}{ext}")
}

/// Writes one image of a package into the folder as `file`, or as the first numbered name that is free or
/// already holds the same bytes, which are then not written again. Returns the image's path.
fn place_image(folder: &Path, file: &str, image: &[u8]) -> Result<PathBuf, ImportError> {
    let mut number = 1;
    loop {
        let to = folder.join(numbered(file, number));
        if !to.exists() {
            std::fs::create_dir_all(folder)
                .and_then(|()| std::fs::write(&to, image))
                .map_err(|source| ImportError::Io { what: to.display().to_string(), source })?;
            return Ok(to);
        }
        if std::fs::read(&to).is_ok_and(|existing| existing == image) {
            return Ok(to);
        }
        number += 1;
    }
}

/// A preset from ShareX's `ImageEffectPreset` JSON. Unknown effects are pushed to `warnings`. `None` when
/// the value is not an object.
pub(crate) fn preset_from_value(value: &Value, warnings: &mut Vec<String>) -> Option<Preset> {
    let object = value.as_object()?;
    let name = object.get("Name").and_then(Value::as_str).unwrap_or_default().to_owned();
    let mut items = Vec::new();
    for item in json::list(object, "Effects") {
        let Some(fields) = item.as_object() else {
            warnings.push("an image effect is not an object; skipped".to_owned());
            continue;
        };
        let type_name = fields.get("$type").and_then(Value::as_str).unwrap_or_default();
        let class = class_name(type_name);
        match effects::parse(class, fields) {
            Some(effect) => items.push(EffectItem { effect, enabled: json::flag(fields, "Enabled").unwrap_or(true) }),
            None => warnings.push(format!("image effect `{class}` has no Laqta equivalent; skipped")),
        }
    }
    Some(Preset { name, effects: items })
}

/// `ShareX.ImageEffectsLib.Brightness, ShareX.ImageEffectsLib` → `Brightness`.
fn class_name(type_name: &str) -> &str {
    type_name.split(',').next().unwrap_or_default().trim().rsplit('.').next().unwrap_or_default()
}

fn preset_to_value(preset: &Preset) -> Result<Value, ImportError> {
    let mut items = Vec::with_capacity(preset.effects.len());
    for item in &preset.effects {
        let (class, mut fields): (&str, Object) = effects::write(&item.effect)
            .ok_or_else(|| ImportError::Unsupported(format!("the `{}` effect has no ShareX class to write", item.effect.name())))?;
        // ShareX's binder resolves only the bare class name (`KnownTypesSerializationBinder`).
        fields.insert("$type".to_owned(), Value::String(class.to_owned()));
        fields.insert("Enabled".to_owned(), Value::Bool(item.enabled));
        items.push(Value::Object(fields));
    }
    let mut root = Map::new();
    root.insert("Name".to_owned(), Value::String(preset.name.clone()));
    root.insert("Effects".to_owned(), Value::Array(items));
    Ok(Value::Object(root))
}
