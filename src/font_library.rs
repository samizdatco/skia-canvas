//
// Font collection management
//
#![allow(non_snake_case)]
use std::sync::{OnceLock};
use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;
use std::fs;
use std::path::Path;
use memmap2::MmapOptions;
use std::collections::HashMap;
use neon::prelude::*;
use neon::types::buffer::TypedArray;

use std::hash::Hash;
use skia_safe::{Data, FontMgr, Rect, Typeface};
use skia_safe::font_style::FontStyle;
use skia_safe::textlayout::{FontCollection, TypefaceFontProvider, TextStyle};
use skia_safe::utils::OrderedFontMgr;

use crate::bridge::*;
use crate::typography::TextMetrics;
use crate::opentype::{FontCapabilities, NamedInstance};
use kurbo::{BezPath, CubicBez, PathEl, Point};
use read_fonts::{model::pen::OutlinePen, types::GlyphId, ps::{cff::CffFontRef, type1::Type1Font}};
use write_fonts::{
  FontBuilder, types::{FWord, NameId, UfWord},
  tables::{
    cmap::Cmap, glyf::{Glyph, GlyfLocaBuilder, SimpleGlyph}, head::{Flags, Head}, hhea::Hhea, hmtx::{Hmtx, LongMetric},
    maxp::Maxp, name::{Name, NameRecord}, os2::{Os2, SelectionFlags}, post::Post,
  },
};

thread_local!( static LIBRARY: OnceLock<RefCell<FontLibrary>> = const{ OnceLock::new() }; );

pub struct FontLibrary{
    mgr: FontMgr,
    collection: Option<FontCollection>,
    fonts: Vec<(Typeface, Option<String>)>,
    sources: HashMap<u32, String>,
    generics_cache: Vec<(Typeface, Option<String>)>,
  }

impl FontLibrary{
  pub fn with_shared<T, F>(f:F) -> T
    where F:FnOnce(&mut FontLibrary) -> T
  {
    LIBRARY.with(|lib_lock|{
      let shared_lib = lib_lock.get_or_init(||{
        // detect linux systems without a working fontconfig setup and use the fallback config in `lib/fonts` instead
        #[cfg(target_os = "linux")]
        {
          let has_config = fs::exists(Path::new("/etc/fonts/fonts.conf")).unwrap_or(false);
          let has_override = std::env::var_os("FONTCONFIG_PATH").is_some() || std::env::var_os("FONTCONFIG_FILE").is_some();
          if !(has_config || has_override){
            if let Some(mut fallback_config_path) = process_path::get_dylib_path(){
              fallback_config_path.set_file_name("fonts");
              unsafe { std::env::set_var("FONTCONFIG_PATH", fallback_config_path); }
            }
          }
        }

        // skia's glyph cache is purged when either the strike-count or max-bytes limit are reached, and the
        // defaults are low enough to be easily hit in a single canvas (2 MB / 2048 strikes), so raise them
        skia_safe::graphics::set_font_cache_limit(16 * 1024 * 1024);
        skia_safe::graphics::set_font_cache_count_limit(8192);

        RefCell::new(FontLibrary{
          mgr:FontMgr::default(), fonts:vec![], sources:HashMap::new(), collection:None, generics_cache:vec![]
        })
      });

      f(&mut shared_lib.borrow_mut())
    })
  }

  pub fn is_empty() -> bool{
    Self::with_shared(|lib| lib.families().is_empty())
  }

  pub fn font_collection(&mut self) -> FontCollection{
    // lazily initialize font collection on first actual use
    if self.collection.is_none(){
      self.collection = Some(self.new_font_collection());
    };

    self.collection.as_ref().unwrap().clone()
  }

  fn new_font_collection(&mut self) -> FontCollection{
    let mut assets = TypefaceFontProvider::new();
    for (font, alias) in self.generics() {
      assets.register_typeface(font.clone(), alias.as_deref());
    }
    for (font, alias) in &self.fonts {
      assets.register_typeface(font.clone(), alias.as_deref());
    }

    let mut style_set = assets.match_family("system-ui");
    let default_fam = match style_set.count() > 1{
      true => style_set.match_style(FontStyle::default()),
      false => self.mgr.legacy_make_typeface(None, FontStyle::default())
    }.map(|f| f.family_name());

    let mut collection = FontCollection::new();
    collection.set_default_font_manager(self.mgr.clone(), default_fam.as_deref());
    collection.set_asset_font_manager(Some(assets.into()));
    collection
  }

  fn generics(&mut self) -> &Vec<(Typeface, Option<String>)> {
    // set up generic font family mappings
    if self.generics_cache.is_empty(){
      let mut generics = vec![];
      let mut font_stacks = HashMap::new();
      font_stacks.insert("serif", vec!["Times", "Nimbus Roman", "Times New Roman", "Tinos", "Noto Serif", "Liberation Serif", "DejaVu Serif", "Source Serif Pro"]);
      font_stacks.insert("sans-serif", vec!["Helvetica", "Helvetica Neue", "Arial Nova", "Arial", "Inter", "Arimo", "Roboto", "Noto Sans", "Liberation Sans", "DejaVu Sans", "Nimbus Sans", "Clear Sans", "Lato", "Cantarell", "Arimo", "Ubuntu"]);
      font_stacks.insert("monospace", vec!["Cascadia Code", "Source Code Pro", "Menlo", "Consolas", "Monaco", "Liberation Mono", "Ubuntu Mono", "Roboto Mono", "Lucida Console", "Monaco", "Courier New", "Courier"]);
      font_stacks.insert("system-ui", vec![".AppleSystemUIFont", "Helvetica Neue", "Ubuntu", "Segoe UI", "Fira Sans", "Roboto", "DroidSans", "Tahoma"]);
      // see also: https://modernfontstacks.com | https://systemfontstack.com | https://www.ctrl.blog/entry/font-stack-text.html

      // Set up mappings for generic font names based on the first match found on the system (or fall back to the system's selection)
      for (generic_name, families) in font_stacks.into_iter() {
        let best_match = families.iter().find_map(|fam| {
          let mut style_set = self.mgr.match_family(fam);
          match style_set.count() > 0{
            true => Some(style_set),
            false => None
          }
        }).or_else(|| {
          let fallback = self.mgr.match_family_style(generic_name, FontStyle::normal())?.family_name();
          Some(self.mgr.match_family(fallback))
        });

        let alias = Some(generic_name.to_string());
        if let Some(mut style_set) = best_match{
          for style_index in 0..style_set.count() {
            if let Some(font) = style_set.new_typeface(style_index){
              generics.push((font, alias.clone()));
            }
          }
        }
      }
      self.generics_cache = generics;
    }

    &self.generics_cache
  }

  pub fn font_mgr(&mut self) -> FontMgr {
    // collect non-system fonts in a provider
    let mut dyn_mgr = TypefaceFontProvider::new();

    // add a sensible fallback as the first font so the default isn't just whatever is alphabetically first
    if let Some(fallback) = self.font_collection()
      .find_typefaces(&["system-ui", "sans-serif", "serif"], FontStyle::normal())
      .into_iter().nth(0){ dyn_mgr.register_typeface(fallback, None); }

    // add generic mappings & user-loaded fonts
    for (font, alias) in self.generics(){
      dyn_mgr.register_typeface(font.clone(), alias.as_deref());
    }
    for (font, alias) in &self.fonts{
      dyn_mgr.register_typeface(font.clone(), alias.as_deref());
    }

    // merge system & non-system fonts into single FontMgr
    let mut union_mgr = OrderedFontMgr::new();
    union_mgr.append(dyn_mgr); // generics & user-loaded fonts
    union_mgr.append(self.mgr.clone()); // system fonts
    union_mgr.into()
  }

  fn families(&self) -> Vec<String>{
    let mut names:Vec<String> = self.mgr.family_names().collect();
    for (font, alias) in &self.fonts {
      names.push(match alias{
        Some(name) => name.clone(),
        None => font.family_name()
      })
    }
    names.sort();
    names.dedup();
    names
  }

  // the concrete family a generic name (e.g., `system-ui`) is mapped to
  fn generic_family(&mut self, generic:&str) -> Option<String>{
    self.generics().iter().find(|(_, alias)| alias.as_deref() == Some(generic)).map(|(font, _)| font.family_name())
  }

  fn family_faces(&mut self, family:&str) -> Vec<Typeface>{
    let registered:Vec<Typeface> = self.fonts.iter()
      .filter(|(font, alias)| alias.as_deref().map_or_else(
        || font.family_name() == family,
        |alias| alias == family))
      .map(|(font, _)| font.clone())
      .collect();

    // user-registered fonts shadow system fonts of the same name
    if !registered.is_empty(){ return registered }

    // generic names report the fonts they're mapped to
    let generic:Vec<Typeface> = self.generics().iter()
      .filter(|(_, alias)| alias.as_deref() == Some(family))
      .map(|(font, _)| font.clone())
      .collect();
    if !generic.is_empty(){ return generic }

    let mut set = self.mgr.match_family(family);
    (0..set.count()).filter_map(|i| set.new_typeface(i)).collect()
  }

  fn family_details(&mut self, family:&str) -> (Vec<f32>, Vec<String>, Vec<String>, FontCapabilities){
    // pull style values out of each font in the family
    let mut weights:Vec<i32> = vec![];
    let mut widths:Vec<String> = vec![];
    let mut styles:Vec<String> = vec![];
    let mut caps = FontCapabilities::default();
    for font in self.family_faces(family){
      let style = font.font_style();
      widths.push(from_width(style.width()));
      styles.push(from_slant(style.slant()));
      weights.push(*style.weight());
      let face = FontCapabilities::new(&font);
      weights.append(&mut face.wght_range()); // if variable: include all supported 100x sizes
      caps.merge(face); // merge variable font axes and opentype features
    }

    // repackage collected values
    widths.sort_by(|a, b| a.replace("normal", "_").partial_cmp(&b.replace("normal", "_")).unwrap());
    widths.dedup();
    styles.sort_by(|a, b| a.replace("normal", "_").partial_cmp(&b.replace("normal", "_")).unwrap());
    styles.dedup();
    weights.sort_unstable();
    weights.dedup();
    let weights = weights.iter().map(|w| *w as f32 ).collect();
    (weights, widths, styles, caps)
  }

  // the index of the registered font with the same name (its alias, or else its family name) & style as the given one
  fn registered(&self, font:&Typeface, alias:&Option<String>) -> Option<usize>{
    let name = |font:&Typeface, alias:&Option<String>| alias.clone().unwrap_or_else(|| font.family_name());
    self.fonts.iter().position(|(old, old_alias)|
      old.font_style() == font.font_style() && name(old, old_alias) == name(font, alias)
    )
  }

  fn load_font(&self, path:&Path, buffer:Option<Data>, mapped:bool) -> Result<Typeface, String>{
    let undecodable = || format!("Could not decode font data in {}", path.display());

    #[cfg(target_os = "linux")]
    if mapped { sigbus::install(); } // print a meaningful error if a mapped font is truncated

    // use buffers as-is, mmap files passed to use() rather than copying them, read normally for load()
    let data = buffer
      .or_else(|| mapped.then_some(path).and_then(|path| fs::File::open(path).ok())
        .and_then(|file| match cfg!(target_os = "macos"){
          // use CoW on macOS to survive file modification, read-only elsewhere
          true => unsafe{ MmapOptions::new().map_copy_read_only(&file) },
          false => unsafe{ MmapOptions::new().map(&file) },
        }.ok())
        .map(Data::new_with_owner)
      )
      .map_or_else(|| fs::read(path).map(Data::new_with_owner), Ok)
      .map_err(|why| format!("{}: \"{}\"", why, path.display()))?;

    // decode woff/woff2 to sfnt, rejecting malformed files rather than passing them to skia
    let data = match data.as_bytes().get(..4){
      Some(b"wOFF") => wuff::decompress_woff1(data.as_bytes()).ok().map(Data::new_with_owner),
      Some(b"wOF2") => wuff::decompress_woff2(data.as_bytes()).ok().map(Data::new_with_owner),
      _ => Some(data),
    }.ok_or_else(undecodable)?;

    self.mgr.new_from_data(data, None).ok_or_else(undecodable)
  }

  // register each font and return the resolution details for name/style collisions
  fn add_family(&mut self, alias:&Option<String>, fonts:&[(Typeface, String)]) -> Vec<(Option<String>, Option<String>)>{
    let is_variable = |face:&Typeface| face.variation_design_parameters().is_some_and(|axes| !axes.is_empty());
    let in_batch = |face:&Typeface| fonts.iter().any(|(font, _)| font.unique_id() == face.unique_id());

    let mut replaces = vec![];
    for (font, filename) in fonts{
      // record font file paths for future resolutions
      self.sources.insert(font.unique_id(), filename.clone());

      // variable fonts always win over static, otherwise last-submitted wins
      replaces.push(match self.registered(font, alias){
        Some(idx) if in_batch(&self.fonts[idx].0) && is_variable(&self.fonts[idx].0) && !is_variable(font) => None,
        slot => {
          let displaced = slot.map(|idx| self.fonts.remove(idx).0);
          self.fonts.push((font.clone(), alias.clone()));
          displaced.map(|old| self.sources[&old.unique_id()].clone())
        }
      });
    }
    self.invalidate();

    // identify the file that was kept for each font that was ultimately skipped
    fonts.iter().zip(replaces).map(|((font, _), replaces)|{
      let replaced_by = self.registered(font, alias)
        .map(|idx| &self.fonts[idx].0)
        .filter(|chosen| chosen.unique_id() != font.unique_id())
        .map(|chosen| self.sources[&chosen.unique_id()].clone());
      (replaces, replaced_by)
    }).collect()
  }

  fn invalidate(&mut self){
    // the font collection and memo caches always need to be invalidated in tandem
    self.collection = None;
    METRICS_CACHE.with_borrow_mut(|cache| cache.clear());
    OUTLINE_CACHE.with_borrow_mut(|cache| cache.clear());
  }

  pub fn update_style(&mut self, orig_style:&TextStyle, spec: &FontSpec) -> Option<TextStyle>{
    let mut style = orig_style.clone();

    // only update the style if a usable family name was specified
    self.font_collection()
      .find_typefaces(&spec.families, spec.style())
      .into_iter().nth(0)
      .map(|typeface| {
        style.set_typeface(typeface);
        style.set_font_families(&spec.families);
        style.set_font_style(spec.style());
        style.set_font_size(spec.size);
        style
      })
  }

  // the typeface a style selects (resolving the implicit default font if no font has been set)
  pub fn font_face(&mut self, style:&TextStyle) -> Option<Typeface>{
    match style.typeface(){
      Some(face) => Some(face),
      None => self.update_style(style, &FontSpec::default())?.typeface(),
    }
  }

  // search for a named instance in the currently selected font family
  pub fn find_instance(&mut self, style:&TextStyle, name:&str) -> Option<NamedInstance>{
    let face = self.font_face(style)?;

    // extract the face's family name/alias
    let family_name = self.fonts.iter().find(|(font, _)| font.unique_id() == face.unique_id())
      .and_then(|(_, alias)| alias.clone())
      .unwrap_or_else(|| face.family_name());

    // search through just the variable fonts for a case-insensitive instance name match
    std::iter::once(face)
      .chain(self.family_faces(&family_name))
      .filter(|face| face.variation_design_parameters().is_some_and(|axes| !axes.is_empty()))
      .find_map(|face| FontCapabilities::new(&face).instances.into_iter()
        .find(|inst| inst.name.to_lowercase() == name.to_lowercase())
      )
  }

  // return data that's already an sfnt as-is and convert Type1/CFF data to TTF
  pub fn sfnt_from(data:&[u8]) -> Option<Cow<'_, [u8]>>{
    if matches!(data.get(..4), Some(b"OTTO" | b"true" | b"ttcf" | [0, 1, 0, 0])){
      Some(Cow::Borrowed(data)) // already an sfnt
    }else if data.first() == Some(&1) && data.get(2).is_some_and(|hdr_size| *hdr_size >= 4){
      Glyphs::from_cff(data)?.into_ttf().map(Cow::Owned)
    }else if data.starts_with(b"%!") || data.starts_with(&[0x80, 1]){
      Glyphs::from_type1(data)?.into_ttf().map(Cow::Owned)
    }else{
      None
    }
  }
}

//
// TrueType synthesis from the outlines of Type 1 & CFF fonts (which would otherwise be drawn as paths)
//

// the glyphs of a Type 1 or CFF font, drawn one at a time into kurbo paths
#[derive(Default)]
struct Glyphs{
  ps_name: String,                       // the original font's FontName
  outlines: Vec<(BezPath, Option<f32>)>, // each glyph's path & advance in charstring order
  outline: BezPath,                      // the glyph currently being drawn (see OutlinePen impl)
}

const UNITS_PER_EM:f32 = 1000.0; // hayro normalises its outlines to this em as well
const ACCURACY:f64 = 1.0;        // max deviation of the quadratic approximation, in font units

impl Glyphs{
  // a bare CFF font (from a PDF's FontFile3 stream)
  fn from_cff(data:&[u8]) -> Option<Self>{
    let font = CffFontRef::new(data, 0, None).ok()?;
    let subfonts = (0..font.num_subfonts()).map(|i| font.subfont(i, &[]).ok()).collect::<Option<Vec<_>>>()?;
    let mut glyphs = Glyphs{ ps_name:font.metadata().and_then(|meta| meta.name()).unwrap_or("CFF").to_string(), ..Default::default() };
    for gid in (0..font.num_glyphs()).map(GlyphId::new){
      let advance = font.subfont_index(gid).and_then(|i| subfonts.get(i as usize))
        .and_then(|subfont| font.draw(subfont, gid, &[], Some(UNITS_PER_EM), &mut glyphs).ok().flatten());
      glyphs.outlines.push((std::mem::take(&mut glyphs.outline), advance));
    }
    Some(glyphs)
  }

  // a pfa or pfb Type 1 font (from a PDF's FontFile stream)
  fn from_type1(data:&[u8]) -> Option<Self>{
    let font = Type1Font::new(data).ok()?;
    let mut glyphs = Glyphs{ ps_name:font.name().unwrap_or("Type1").to_string(), ..Default::default() };
    for gid in (0..font.num_glyphs()).map(GlyphId::new){
      let advance = font.draw(gid, Some(UNITS_PER_EM), &mut glyphs).ok().flatten();
      glyphs.outlines.push((std::mem::take(&mut glyphs.outline), advance));
    }
    Some(glyphs)
  }

  fn into_ttf(self) -> Option<Vec<u8>>{
    let ps_name = self.ps_name.as_str();
    let mut glyf = GlyfLocaBuilder::new();
    let (mut metrics, mut bbox, mut max_points, mut max_contours) = (vec![], [0i16; 4], 0, 0);
    for (path, advance) in self.outlines{
      // replace each cubic with quadratics
      let mut last = Point::ZERO;
      let quadratic:BezPath = path.elements().iter().flat_map(|el| match *el{
        PathEl::CurveTo(c1, c2, p) => {
          let quads = CubicBez::new(last, c1, c2, p).to_quads(ACCURACY).map(|(_, _, q)| PathEl::QuadTo(q.p1, q.p2)).collect::<Vec<_>>();
          last = p;
          quads
        }
        el => { if let Some(p) = el.end_point(){ last = p } vec![el] }
      }).collect();

      let glyph = match SimpleGlyph::from_bezpath(&quadratic){
        Ok(g) if !g.contours.is_empty() => g,
        _ => { glyf.add_glyph(&Glyph::Empty).ok()?; metrics.push(LongMetric{ advance:advance.unwrap_or(0.0) as u16, side_bearing:0 }); continue }
      };
      let b = glyph.bbox;
      bbox = [bbox[0].min(b.x_min), bbox[1].min(b.y_min), bbox[2].max(b.x_max), bbox[3].max(b.y_max)];
      max_points = max_points.max(glyph.contours.iter().map(|c| c.len()).sum::<usize>());
      max_contours = max_contours.max(glyph.contours.len());
      // TrueType rasterizers shift each outline so that xMin lands on its left sidebearing
      metrics.push(LongMetric{ advance:advance.unwrap_or(0.0).round().clamp(0.0, 65535.0) as u16, side_bearing:b.x_min });
      glyf.add_glyph(&glyph).ok()?;
    }
    let (glyf, loca, loca_format) = glyf.build();
    let [x_min, y_min, x_max, y_max] = bbox;
    let n = metrics.len() as u16;

    let head = Head{
      flags:Flags::BASELINE_AT_Y_0 | Flags::LSB_AT_X_0 | Flags::FORCE_INTEGER_PPEM, units_per_em:UNITS_PER_EM as u16, x_min, y_min, x_max, y_max,
      lowest_rec_ppem:8, font_direction_hint:2, index_to_loc_format:loca_format as i16, ..Default::default()
    };
    let hhea = Hhea::new(
      FWord::new(y_max), FWord::new(y_min), FWord::new(0), UfWord::new(metrics.iter().map(|m| m.advance).max().unwrap_or(0)),
      FWord::new(x_min), FWord::new(0), FWord::new(x_max), 1, 0, 0, n,
    );
    let maxp = Maxp{
      max_points:Some(max_points as u16), max_contours:Some(max_contours as u16), max_composite_points:Some(0), max_composite_contours:Some(0), max_zones:Some(1),
      max_twilight_points:Some(0), max_storage:Some(0), max_function_defs:Some(0), max_instruction_defs:Some(0), max_stack_elements:Some(0),
      max_size_of_instructions:Some(0), max_component_elements:Some(0), max_component_depth:Some(0), ..Maxp::new(n)
    };
    let os2 = Os2{
      x_avg_char_width:(metrics.iter().map(|m| m.advance as u32).sum::<u32>() / n.max(1) as u32) as i16, us_weight_class:400, us_width_class:5,
      fs_selection:SelectionFlags::REGULAR, us_first_char_index:0xFFFF, us_last_char_index:0xFFFF, s_typo_ascender:y_max, s_typo_descender:y_min,
      us_win_ascent:y_max.max(0) as u16, us_win_descent:(-y_min).max(0) as u16, ul_code_page_range_1:Some(0), ul_code_page_range_2:Some(0),
      sx_height:Some(0), s_cap_height:Some(0), us_default_char:Some(0), us_break_char:Some(32), us_max_context:Some(0), ..Default::default()
    };
    let postscript_name:String = ps_name.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect(); // the name table's version can't hold spaces or punctuation
    let names = [(NameId::FAMILY_NAME, ps_name), (NameId::SUBFAMILY_NAME, "Regular"), (NameId::FULL_NAME, ps_name), (NameId::POSTSCRIPT_NAME, &postscript_name)];
    let name = Name::new([(1, 0, 0), (3, 1, 0x409)].into_iter() // mac roman, then windows unicode (records must stay sorted)
      .flat_map(|(platform, encoding, language)| names.iter().map(move |(id, s)| NameRecord::new(platform, encoding, language, *id, s.to_string().into()))).collect());

    let mut font = FontBuilder::new();
    font.add_table(&head).ok()?.add_table(&hhea).ok()?.add_table(&Hmtx::new(metrics, vec![])).ok()?.add_table(&maxp).ok()?
      .add_table(&glyf).ok()?.add_table(&loca).ok()?.add_table(&os2).ok()?.add_table(&Post::default()).ok()?.add_table(&name).ok()?
      .add_table(&Cmap::from_mappings([]).ok()?).ok()?; // an empty cmap: glyphs are addressed by id, unicode travels with the text runs
    Some(font.build())
  }
}

// add `read-fonts` support and drop segments that arrive before a move_to
impl OutlinePen for Glyphs{
  fn move_to(&mut self, x:f32, y:f32){ self.outline.move_to((x as f64, y as f64)) }
  fn line_to(&mut self, x:f32, y:f32){ if !self.outline.elements().is_empty(){ self.outline.line_to((x as f64, y as f64)) } }
  fn quad_to(&mut self, cx:f32, cy:f32, x:f32, y:f32){
    if !self.outline.elements().is_empty(){ self.outline.quad_to((cx as f64, cy as f64), (x as f64, y as f64)) }
  }
  fn curve_to(&mut self, cx0:f32, cy0:f32, cx1:f32, cy1:f32, x:f32, y:f32){
    if !self.outline.elements().is_empty(){ self.outline.curve_to((cx0 as f64, cy0 as f64), (cx1 as f64, cy1 as f64), (x as f64, y as f64)) }
  }
  fn close(&mut self){ if !self.outline.elements().is_empty(){ self.outline.close_path() } }
}

//
// Memoization
//

// two-generation cache: when a generation fills up, the prior one is evicted and a new one is added
// (hashed with ahash: the keys are small & hashed per glyph, where std's SipHash dominated the lookup cost)
struct GenCache<K, V>{
  hot: HashMap<K, V, ahash::RandomState>,
  cold: HashMap<K, V, ahash::RandomState>,
  cap: usize, // max size: 2×cap
}

impl<K:Eq + Hash + Clone, V:Clone> GenCache<K, V>{
  fn new(cap:usize) -> Self{
    GenCache{hot: HashMap::default(), cold: HashMap::default(), cap}
  }

  fn clear(&mut self){
    self.hot.clear();
    self.cold.clear();
  }

  fn get(&mut self, key:&K) -> Option<V>{
    if let Some(val) = self.hot.get(key){ return Some(val.clone()) }
    let val = self.cold.remove(key)?;
    self.put(key.clone(), val.clone()); // a cold hit is re-promoted into the current generation
    Some(val)
  }

  fn put(&mut self, key:K, val:V){
    if self.hot.len() >= self.cap{
      self.cold = std::mem::take(&mut self.hot); // demote; the old cold generation drops here
    }
    self.hot.insert(key, val);
  }
}

// text metrics cache (memoizes repeated measureText calls)
pub type MetricsKey = (u64, String, Option<u32>); // (state hash, text, maxWidth bits)
const METRICS_CAP: usize = 2048;

// glyph bounds cache (memoizes glyph outline -> bounds extraction)
pub type OutlineKey = (u32, skia_safe::GlyphId, u32, bool, bool); // (typeface id, glyph, font size bits, fake bold, fake italic)
const OUTLINE_CAP: usize = 16384;

thread_local!(
  static METRICS_CACHE: RefCell<GenCache<MetricsKey, Rc<TextMetrics>>> = RefCell::new(GenCache::new(METRICS_CAP));
  static OUTLINE_CACHE: RefCell<GenCache<OutlineKey, Option<Rect>>> = RefCell::new(GenCache::new(OUTLINE_CAP));
);

// retrieve (or compute) the full multi-line metrics for a given typesetting run
pub fn cached_metrics(key:MetricsKey, compute:impl FnOnce() -> TextMetrics) -> Rc<TextMetrics>{
  if let Some(metrics) = METRICS_CACHE.with_borrow_mut(|cache| cache.get(&key)){
    return metrics
  }
  let metrics = Rc::new(compute()); // release the cache borrow to prevent reentrant deadlocks
  METRICS_CACHE.with_borrow_mut(|cache| cache.put(key, metrics.clone()));
  metrics
}

// retrieve (or compute) a glyph's precise bounds (`None` for glyphs without outlines)
pub fn cached_glyph_bounds(face:u32, size:f32, fake_bold:bool, fake_italic:bool, glyphs:&[skia_safe::GlyphId], mut compute:impl FnMut(skia_safe::GlyphId) -> Option<Rect>) -> Vec<Option<Rect>>{
  OUTLINE_CACHE.with_borrow_mut(|cache| glyphs.iter().map(|&glyph| {
    let key = (face, glyph, size.to_bits(), fake_bold, fake_italic);
    cache.get(&key).unwrap_or_else(|| {
      let bounds = compute(glyph);
      cache.put(key, bounds);
      bounds
    })
  }).collect())
}


//
// Crash reports for mapped fonts
//

// linux raises SIGBUS when a mapped file has been truncated (macOS keeps a snapshot instead)
#[cfg(target_os = "linux")]
mod sigbus{
  use std::sync::OnceLock;

  static PREVIOUS: OnceLock<libc::sigaction> = OnceLock::new();

  pub fn install(){
    // lazily install the handler on first use
    PREVIOUS.get_or_init(|| unsafe{
      let mut action:libc::sigaction = std::mem::zeroed();
      let mut previous = std::mem::zeroed();
      action.sa_sigaction = on_sigbus as *const () as usize;
      action.sa_flags = libc::SA_SIGINFO;
      libc::sigaction(libc::SIGBUS, &action, &mut previous);
      previous
    });
  }

  extern "C" fn on_sigbus(_signal:libc::c_int, info:*mut libc::siginfo_t, _context:*mut libc::c_void){
    // identify the mapped font that was modified
    let addr = unsafe{ (*info).si_addr() } as usize;
    let maps = std::fs::read_to_string("/proc/self/maps").unwrap_or_default();
    let path = maps.lines().find_map(|line|{
      let (range, rest) = line.split_once(' ')?;
      let (start, end) = range.split_once('-')?;
      let span = usize::from_str_radix(start, 16).ok()?..usize::from_str_radix(end, 16).ok()?;
      span.contains(&addr).then(|| rest.find('/').map(|i| &rest[i..]))?
    });
    if let Some(path) = path{
      eprintln!("The font \"{path}\" was truncated or rewritten while in use (try using FontLibrary.load() instead)");
    }

    // let signal bubble up to the previously installed handler
    if let Some(previous) = PREVIOUS.get(){
      unsafe{ libc::sigaction(libc::SIGBUS, previous, std::ptr::null_mut()); }
    }
  }
}

//
// Javascript Methods
//

pub fn get_families(mut cx: FunctionContext) -> JsResult<JsArray> {
  strings_to_array(&mut cx, &FontLibrary::with_shared(|lib|
    lib.families()
  ))
}

pub fn has(mut cx: FunctionContext) -> JsResult<JsBoolean> {
  let family = string_arg(&mut cx, 1, "familyName")?;
  let found = FontLibrary::with_shared(|lib|
    lib.families().contains(&family) || lib.generic_family(&family).is_some()
  );
  Ok(cx.boolean(found))
}

pub fn family(mut cx: FunctionContext) -> JsResult<JsValue> {
  let family = string_arg(&mut cx, 1, "familyName")?;
  let (weights, widths, styles, caps) = FontLibrary::with_shared(|lib|
    lib.family_details(&family)
  );

  if weights.is_empty() {
    return Ok(cx.undefined().upcast())
  }

  // generic names report the concrete family they're mapped to
  let family = FontLibrary::with_shared(|lib| lib.generic_family(&family)).unwrap_or(family);

  let instances = caps.instances_object(&mut cx, styles.len() > 1)?;
  let weights = floats_to_array(&mut cx, &weights)?;
  let widths = strings_to_array(&mut cx, &widths)?;
  let styles = strings_to_array(&mut cx, &styles)?;
  let variations = caps.variations_object(&mut cx)?;
  let features = caps.features_object(&mut cx)?;

  let details = JsObject::new(&mut cx);
  details.prop(&mut cx, "family").set(family)?;
  details.prop(&mut cx, "weights").set(weights)?;
  details.prop(&mut cx, "widths").set(widths)?;
  details.prop(&mut cx, "styles").set(styles)?;
  details.prop(&mut cx, "variable").set(!caps.axes.is_empty())?;
  details.prop(&mut cx, "variations").set(variations)?;
  details.prop(&mut cx, "instances").set(instances)?;
  details.prop(&mut cx, "features").set(features)?;

  Ok(details.upcast())
}

pub fn addFamily(mut cx: FunctionContext) -> JsResult<JsValue> {
  let alias = opt_string_arg(&mut cx, 1);
  let sources = cx.argument::<JsArray>(2)?.to_vec(&mut cx)?;
  let mapped = bool_arg_or(&mut cx, 3, false);

  // read each source as either a buffer of font data or a file path
  let sources = sources.into_iter().map(|source| match source.downcast::<JsTypedArray<u8>, _>(&mut cx){
    Ok(buffer) => Ok(("::Buffer::".to_string(), Some(Data::new_copy(buffer.as_slice(&cx))))),
    Err(_) => Ok((source.to_string(&mut cx)?.value(&mut cx), None)),
  }).collect::<NeonResult<Vec<_>>>()?;

  // load and parse all the fonts
  let fonts = sources.into_iter()
    .map(|(filename, buffer)| FontLibrary::with_shared(|lib| lib.load_font(Path::new(&filename), buffer, mapped)).map(|font| (font, filename)))
    .collect::<Result<Vec<_>, _>>()
    .or_else(|msg| cx.throw_error(msg))?;

  // if all of the fonts are valid, register them with the library
  let conflicts = FontLibrary::with_shared(|lib| lib.add_family(&alias, &fonts));

  // add family/weight/width/slant/replacement details to the return value
  let results = JsArray::new(&mut cx, fonts.len());
  for (i, ((font, filename), (replaces, replaced_by))) in fonts.iter().zip(conflicts).enumerate(){
    let details = typeface_details(&mut cx, filename, font, alias.clone())?;
    if let Some(file) = replaces{ details.prop(&mut cx, "replaces").set(file)?; }
    if let Some(file) = replaced_by{ details.prop(&mut cx, "replacedBy").set(file)?; }
    results.set(&mut cx, i as u32, details)?;
  }

  Ok(results.upcast())
}

pub fn reset(mut cx: FunctionContext) -> JsResult<JsUndefined> {
  FontLibrary::with_shared(|lib|{
    lib.fonts.clear();
    lib.sources.clear();
    lib.invalidate();
  });

  Ok(cx.undefined())
}
