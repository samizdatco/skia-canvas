//
// Font management & metrics
//

"use strict"

const {RustClass, inspect, REPR} = require('./neon'),
      {filePath} = require('../urls')

// human-readable names for the registered OpenType feature tags (from the OT 1.9.1 registry)
// see: <https://learn.microsoft.com/typography/opentype/spec/featurelist>
const FEATURE_LABELS = {
  aalt:"Access All Alternates", abvf:"Above-base Forms", abvm:"Above-base Mark Positioning",
  abvs:"Above-base Substitutions", afrc:"Alternative Fractions", akhn:"Akhand",
  apkn:"Kerning for Alternate Proportional Widths", blwf:"Below-base Forms",
  blwm:"Below-base Mark Positioning", blws:"Below-base Substitutions", calt:"Contextual Alternates",
  case:"Case-Sensitive Forms", ccmp:"Glyph Composition / Decomposition", cfar:"Conjunct Form After Ro",
  chws:"Contextual Half-width Spacing", cjct:"Conjunct Forms", clig:"Contextual Ligatures",
  cpct:"Centered CJK Punctuation", cpsp:"Capital Spacing", cswh:"Contextual Swash",
  curs:"Cursive Positioning", c2pc:"Petite Capitals From Capitals", c2sc:"Small Capitals From Capitals",
  dist:"Distances", dlig:"Discretionary Ligatures", dnom:"Denominators", dtls:"Dotless Forms",
  expt:"Expert Forms", falt:"Final Glyph on Line Alternates", fin2:"Terminal Forms #2",
  fin3:"Terminal Forms #3", fina:"Terminal Forms", flac:"Flattened Accent Forms", frac:"Fractions",
  fwid:"Full Widths", half:"Half Forms", haln:"Halant Forms", halt:"Alternate Half Widths",
  hist:"Historical Forms", hkna:"Horizontal Kana Alternates", hlig:"Historical Ligatures",
  hngl:"Hangul", hojo:"Hojo Kanji Forms", hwid:"Half Widths", init:"Initial Forms",
  isol:"Isolated Forms", ital:"Italics", jalt:"Justification Alternates", jp78:"JIS78 Forms",
  jp83:"JIS83 Forms", jp90:"JIS90 Forms", jp04:"JIS2004 Forms", kern:"Kerning", lfbd:"Left Bounds",
  liga:"Standard Ligatures", ljmo:"Leading Jamo Forms", lnum:"Lining Figures", locl:"Localized Forms",
  ltra:"Left-to-right Alternates", ltrm:"Left-to-right Mirrored Forms", mark:"Mark Positioning",
  med2:"Medial Forms #2", medi:"Medial Forms", mgrk:"Mathematical Greek", mkmk:"Mark to Mark Positioning",
  mset:"Mark Positioning via Substitution", nalt:"Alternate Annotation Forms", nlck:"NLC Kanji Forms",
  nukt:"Nukta Forms", numr:"Numerators", onum:"Oldstyle Figures", opbd:"Optical Bounds",
  ordn:"Ordinals", ornm:"Ornaments", palt:"Proportional Alternate Widths", pcap:"Petite Capitals",
  pkna:"Proportional Kana", pnum:"Proportional Figures", pref:"Pre-base Forms", pres:"Pre-base Substitutions",
  pstf:"Post-base Forms", psts:"Post-base Substitutions", pwid:"Proportional Widths", qwid:"Quarter Widths",
  rand:"Randomize", rclt:"Required Contextual Alternates", rkrf:"Rakar Forms", rlig:"Required Ligatures",
  rphf:"Reph Form", rtbd:"Right Bounds", rtla:"Right-to-left Alternates", rtlm:"Right-to-left Mirrored Forms",
  ruby:"Ruby Notation Forms", rvrn:"Required Variation Alternates", salt:"Stylistic Alternates",
  sinf:"Scientific Inferiors", size:"Optical size", smcp:"Small Capitals", smpl:"Simplified Forms",
  ssty:"Math Script-style Alternates", stch:"Stretching Glyph Decomposition", subs:"Subscript",
  sups:"Superscript", swsh:"Swash", titl:"Titling", tjmo:"Trailing Jamo Forms", tnam:"Traditional Name Forms",
  tnum:"Tabular Figures", trad:"Traditional Forms", twid:"Third Widths", unic:"Unicase",
  valt:"Alternate Vertical Metrics", vapk:"Kerning for Alternate Proportional Vertical Metrics",
  vatu:"Vattu Variants", vchw:"Vertical Contextual Half-width Spacing", vert:"Vertical Alternates",
  vhal:"Alternate Vertical Half Metrics", vjmo:"Vowel Jamo Forms", vkna:"Vertical Kana Alternates",
  vkrn:"Vertical Kerning", vpal:"Proportional Alternate Vertical Metrics", vrt2:"Vertical Alternates and Rotation",
  vrtr:"Vertical Alternates for Rotation", zero:"Slashed Zero",
}

// whether features accept a 0/1..N index value rather than just a 0/1 toggle
const INDEXED_FEATURES = new Set(['aalt', 'salt', 'nalt', 'swsh', 'cswh', 'ornm'])

// add arg-type fields and missing feature labels to a Font or FontFamily
function expandFontFeatures(font){
  if (!font) return font

  let features = {}
  for (let tag of Object.keys(font.features)){
    let ss = /^ss([0-9][0-9])$/.exec(tag),
        cv = /^cv([0-9][0-9])$/.exec(tag),
        type = INDEXED_FEATURES.has(tag) || cv ? 'indexed' : 'on/off',
        label = font.features[tag] || FEATURE_LABELS[tag] ||
                (ss && `Stylistic Set ${parseInt(ss[1], 10)}`) ||
                (cv && `Character Variant ${parseInt(cv[1], 10)}`)

    features[tag] = label ? {label, type} : {type}
  }

  return Object.assign(font, {features})
}

class FontLibrary extends RustClass {
  constructor(){
    super(FontLibrary)
  }

  get families(){ return this.prop('families') }

  has(familyName){ return this.ƒ('has', familyName) }
  family(name){ return expandFontFeatures(this.ƒ('family', name)) }
  use(...args){ return this.#addFamily(args, true) }
  load(...args){ return this.#addFamily(args, false) }
  reset(){ return this.ƒ('reset') }

  #addFamily(args, mapped){
    args = args.map(filePath) // convert URLs to paths
    let [alias, fonts] = args.length == 2 ? args : [undefined, args[0]],
        hasValidAlias = args.length == 1 || typeof alias == 'string',
        isFontList = typeof fonts == 'string' || Array.isArray(fonts) || fonts instanceof Uint8Array,
        isFamilyMap = args.length == 1 && !isFontList && typeof fonts == 'object' && fonts !== null,
        sources = list => [list].flat().map(src => {
          if (mapped && src instanceof Uint8Array) throw new Error("FontLibrary.use() only accepts file paths (pass buffers to load() instead)")
          return filePath(src)
        })

    if (isFamilyMap){
      // use({family: paths[], ...})
      let results = {}
      for (let [name, paths] of Object.entries(fonts)){
        results[name] = this.ƒ("addFamily", name, sources(paths), mapped).map(expandFontFeatures)
      }
      return results
    }else if (hasValidAlias && isFontList){
      // use(paths[]) or use(alias, paths[])
      return this.ƒ("addFamily", alias, sources(fonts), mapped).map(expandFontFeatures)
    }else{
      let orBuffers = mapped ? '' : '/buffers'
      throw new Error(`Expected an array of file paths${orBuffers} or an object mapping family names to font files`)
    }
  }
}

class TextMetrics{
  constructor([metrics, lineNums, runNums, families]){
    // rebuild the per-run & per-line objects from their flattened form
    let runs = families.map((family, r) => {
      let [x, y, width, height, ascent, descent, capHeight, xHeight, underline, strikethrough] = runNums.subarray(r*10, r*10+10)
      return {
        x, y, width, height, family, ascent, descent, capHeight, xHeight,
        underline: isNaN(underline) ? null : underline, // underline & strikethrough positions are optional
        strikethrough: isNaN(strikethrough) ? null : strikethrough,
      }
    })
    let lines = Array.from({length:lineNums.length / 13}, (_, i) => {
      let [x, y, width, height, baseline, hangingBaseline, alphabeticBaseline, ideographicBaseline,
           ascent, descent, startIndex, endIndex, runsEnd] = lineNums.subarray(i*13, i*13+13),
          runsStart = i ? lineNums[i*13 - 1] : 0 // the line's run indices start where the previous line's ended
      return {
        x, y, width, height, baseline, hangingBaseline, alphabeticBaseline, ideographicBaseline,
        ascent, descent, startIndex, endIndex, runs:runs.slice(runsStart, runsEnd),
      }
    })

    // unpack the whole-text-block metrics
    let [width, actualBoundingBoxLeft, actualBoundingBoxRight, actualBoundingBoxAscent, actualBoundingBoxDescent,
         fontBoundingBoxAscent, fontBoundingBoxDescent, emHeightAscent, emHeightDescent,
         hangingBaseline, alphabeticBaseline, ideographicBaseline] = metrics

    Object.assign(this, {
      width, actualBoundingBoxLeft, actualBoundingBoxRight, actualBoundingBoxAscent, actualBoundingBoxDescent,
      fontBoundingBoxAscent, fontBoundingBoxDescent, emHeightAscent, emHeightDescent,
      hangingBaseline, alphabeticBaseline, ideographicBaseline, lines
    })
  }
}


module.exports = {FontLibrary:new FontLibrary(), TextMetrics}
