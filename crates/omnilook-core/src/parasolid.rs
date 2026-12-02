//! Parasolid transmit files (`.x_t`, `.x_b`, `.xmt_txt`, `.xmt_bin`) converted to ISO-10303-21
//! STEP AP214 so the desktop's Open CASCADE viewer renders them with full assembly hierarchy,
//! part names, colours, and disk GLB caching.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fmt::Write as _,
    fs,
    path::Path,
};

use parasolid_core::{
    BuiltinProfileRegistry, DocumentLimits, InspectionLimits, SchemaKey,
    brep::{
        AttributeField, AttributeOwner, Body, BodyKind, BrepId, BrepModel, CurveKind, Edge, Face,
        InstancePart, NurbsCurve, NurbsSurface, RegionKind, Sense, SurfaceKind, Transform, Vector3,
        map_xb_brep, map_xt_brep,
    },
    inspect_xb, inspect_xt, parse_xb, parse_xt,
};

/// File extensions recognised as Parasolid transmit files.
pub fn is_parasolid_ext(ext: &str) -> bool {
    matches!(ext, "x_t" | "x_b" | "xmt_txt" | "xmt_bin")
}

/// True when the leading bytes match a Parasolid text or neutral-binary transmit header.
pub fn looks_like_parasolid(head: &[u8]) -> bool {
    if head.windows(11).any(|w| w == b"**PARASOLID") {
        return true;
    }
    // Neutral-binary transmit begins with a length-prefixed ASCII header containing `MC=` / `SCH_`.
    head.windows(4).any(|w| w == b"SCH_")
        && (head.windows(3).any(|w| w == b"MC=") || head.windows(5).any(|w| w == b"FRU=P"))
}

/// Reads a Parasolid file from disk and converts it to STEP AP214 bytes.
pub fn to_step_file(path: &Path) -> Result<Vec<u8>, String> {
    to_step_file_opts(path, false)
}

/// Reads a Parasolid file from disk and converts it to STEP AP214 bytes, optionally lifting node
/// and file-size caps.
pub fn to_step_file_opts(path: &Path, unlimited: bool) -> Result<Vec<u8>, String> {
    let bytes = fs::read(path).map_err(|e| format!("read failed: {e}"))?;
    to_step_bytes_opts(&bytes, unlimited)
}

/// Parses Parasolid `.x_t` or `.x_b` bytes and emits ISO-10303-21 STEP AP214 bytes.
pub fn to_step_bytes(bytes: &[u8]) -> Result<Vec<u8>, String> {
    to_step_bytes_opts(bytes, false)
}

/// Parses Parasolid `.x_t` or `.x_b` bytes and emits ISO-10303-21 STEP AP214 bytes, optionally
/// lifting node and file-size caps.
pub fn to_step_bytes_opts(bytes: &[u8], unlimited: bool) -> Result<Vec<u8>, String> {
    let brep = parse_brep(bytes, unlimited)?;
    let step = emit_step(&brep);
    Ok(step.into_bytes())
}

fn parse_brep(bytes: &[u8], unlimited: bool) -> Result<BrepModel, String> {
    let registry =
        BuiltinProfileRegistry::compiled().map_err(|e| format!("parasolid registry: {e}"))?;
    let (insp_limits, limits) = if unlimited {
        (
            InspectionLimits {
                max_file_size: usize::MAX / 2,
                max_string_bytes: usize::MAX / 4,
            },
            DocumentLimits {
                max_file_size: usize::MAX / 2,
                max_nodes: usize::MAX / 4,
                max_schema_types: 1_048_576,
                max_fields_per_type: 65_536,
                max_string_bytes: usize::MAX / 4,
                max_variable_elements: usize::MAX / 4,
            },
        )
    } else {
        (
            InspectionLimits::default(),
            DocumentLimits {
                max_nodes: 4_000_000,
                ..DocumentLimits::default()
            },
        )
    };

    let is_text = bytes
        .get(..256)
        .is_some_and(|h| h.windows(11).any(|w| w == b"**PARASOLID"));

    if is_text {
        let header =
            inspect_xt(bytes, insp_limits).map_err(|e| format!("parasolid text header: {e}"))?;
        let key =
            SchemaKey::parse(&header.schema_key).map_err(|e| format!("parasolid schema: {e}"))?;
        let provider = registry
            .provider_for_key(&key)
            .ok_or_else(|| format!("unsupported parasolid schema: {}", header.schema_key))?;
        let doc =
            parse_xt(bytes, &provider, limits).map_err(|e| format!("parasolid text parse: {e}"))?;
        map_xt_brep(&doc).map_err(|e| format!("parasolid brep map: {e}"))
    } else {
        let header =
            inspect_xb(bytes, insp_limits).map_err(|e| format!("parasolid binary header: {e}"))?;
        let key =
            SchemaKey::parse(&header.schema_key).map_err(|e| format!("parasolid schema: {e}"))?;
        let provider = registry
            .provider_for_key(&key)
            .ok_or_else(|| format!("unsupported parasolid schema: {}", header.schema_key))?;
        let doc = parse_xb(bytes, &provider, limits)
            .map_err(|e| format!("parasolid binary parse: {e}"))?;
        map_xb_brep(&doc).map_err(|e| format!("parasolid brep map: {e}"))
    }
}

/// Encodes a string for STEP Part 21: escapes `'` and `\`, and writes non-ASCII via `\X2\...\X0\`.
fn step_str(raw: &str) -> String {
    let decoded = decode_parasolid_text(raw);
    let mut out = String::with_capacity(decoded.len() + 2);
    out.push('\'');
    let mut in_x2 = false;
    for ch in decoded.chars() {
        if ch.is_ascii() && (ch as u32) >= 0x20 && (ch as u32) <= 0x7e {
            if in_x2 {
                out.push_str("\\X0\\");
                in_x2 = false;
            }
            match ch {
                '\'' => out.push_str("''"),
                '\\' => out.push_str("\\\\"),
                _ => out.push(ch),
            }
        } else if !ch.is_control() {
            if !in_x2 {
                out.push_str("\\X2\\");
                in_x2 = true;
            }
            let mut buf = [0u16; 2];
            for unit in ch.encode_utf16(&mut buf) {
                let _ = write!(out, "{unit:04X}");
            }
        }
    }
    if in_x2 {
        out.push_str("\\X0\\");
    }
    out.push('\'');
    out
}

/// Parasolid `CHAR_VALUES` are mapped 1:1 from bytes to chars (Latin-1); Chinese CAD exporters
/// (e.g. SolidWorks on Windows) often write raw GBK or UTF-8 bytes there.
fn decode_parasolid_text(s: &str) -> String {
    if s.is_ascii() {
        return s.to_owned();
    }
    // If every char fits in u8, recover the original byte sequence and decode as UTF-8 or GBK.
    if s.chars().all(|c| (c as u32) <= 0xff) {
        let bytes: Vec<u8> = s.chars().map(|c| c as u8).collect();
        if let Ok(utf8) = std::str::from_utf8(&bytes) {
            return utf8.to_owned();
        }
        let (decoded, _, _) = encoding_rs::GBK.decode(&bytes);
        return decoded.into_owned();
    }
    s.to_owned()
}

fn fmt_f(v: f64) -> String {
    if !v.is_finite() || v == 0.0 {
        return "0.".to_owned();
    }
    let s = format!("{v:.12}");
    if let Some((head, tail)) = s.split_once('.') {
        let trimmed = tail.trim_end_matches('0');
        format!("{head}.{trimmed}")
    } else {
        format!("{s}.")
    }
}

fn norm(v: Vector3) -> Vector3 {
    let l = (v.x * v.x + v.y * v.y + v.z * v.z).sqrt();
    if l > 1e-15 {
        Vector3 {
            x: v.x / l,
            y: v.y / l,
            z: v.z / l,
        }
    } else {
        Vector3 {
            x: 0.0,
            y: 0.0,
            z: 1.0,
        }
    }
}

fn cross(a: Vector3, b: Vector3) -> Vector3 {
    Vector3 {
        x: a.y * b.z - a.z * b.y,
        y: a.z * b.x - a.x * b.z,
        z: a.x * b.y - a.y * b.x,
    }
}

fn dot(a: Vector3, b: Vector3) -> f64 {
    a.x * b.x + a.y * b.y + a.z * b.z
}

fn ortho_ref(axis: Vector3, hint: Vector3) -> Vector3 {
    let a = norm(axis);
    let proj = dot(hint, a);
    let perp = Vector3 {
        x: hint.x - proj * a.x,
        y: hint.y - proj * a.y,
        z: hint.z - proj * a.z,
    };
    let l = (perp.x * perp.x + perp.y * perp.y + perp.z * perp.z).sqrt();
    if l > 1e-12 {
        Vector3 {
            x: perp.x / l,
            y: perp.y / l,
            z: perp.z / l,
        }
    } else {
        let fallback = if a.x.abs() < 0.9 {
            Vector3 {
                x: 1.0,
                y: 0.0,
                z: 0.0,
            }
        } else {
            Vector3 {
                x: 0.0,
                y: 1.0,
                z: 0.0,
            }
        };
        norm(cross(a, fallback))
    }
}

type Rgb = [u8; 3];

struct StepWriter<'a> {
    brep: &'a BrepModel,
    out: String,
    next_id: u32,
    app_ctx: u32,
    prod_ctx: u32,
    pdc: u32,
    geom_ctx: u32,
    origin_ax2: u32,
    vertex_cache: HashMap<BrepId, u32>,
    edge_cache: HashMap<BrepId, u32>,
    surface_cache: HashMap<BrepId, (u32, bool)>,
    curve_cache: HashMap<BrepId, (u32, bool)>,
    style_cache: HashMap<Rgb, u32>,
    styled_items: Vec<u32>,
    body_names: HashMap<BrepId, String>,
    assy_names: HashMap<BrepId, String>,
    inst_names: HashMap<BrepId, String>,
    body_colors: HashMap<BrepId, Rgb>,
    face_colors: HashMap<BrepId, Rgb>,
}

impl<'a> StepWriter<'a> {
    fn new(brep: &'a BrepModel) -> Self {
        let mut body_names = HashMap::new();
        let mut assy_names = HashMap::new();
        let mut inst_names = HashMap::new();
        let mut body_colors = HashMap::new();
        let mut face_colors = HashMap::new();

        for attr in &brep.attributes {
            let id = attr.identifier.as_str();
            if id == "SDL/TYSA_NAME" || id == "SDL/TYSA_UNAME" {
                let text = attr.fields.iter().find_map(|f| match f {
                    AttributeField::Unicode(s) if !s.is_empty() => Some(s.clone()),
                    AttributeField::Text(s) if !s.is_empty() => Some(s.clone()),
                    _ => None,
                });
                if let Some(name) = text {
                    match attr.owner {
                        AttributeOwner::Body(bid) => {
                            body_names.entry(bid).or_insert(name);
                        }
                        AttributeOwner::Assembly(aid) => {
                            assy_names.entry(aid).or_insert(name);
                        }
                        AttributeOwner::Instance(iid) => {
                            inst_names.entry(iid).or_insert(name);
                        }
                        _ => {}
                    }
                }
            } else if id == "SDL/TYSA_COLOUR"
                && let Some(AttributeField::Reals(reals)) = attr.fields.first()
                && reals.len() >= 3
                && let (Some(r), Some(g), Some(b)) = (reals[0], reals[1], reals[2])
            {
                let rgb = [
                    (r.clamp(0.0, 1.0) * 255.0).round() as u8,
                    (g.clamp(0.0, 1.0) * 255.0).round() as u8,
                    (b.clamp(0.0, 1.0) * 255.0).round() as u8,
                ];
                match attr.owner {
                    AttributeOwner::Body(bid) => {
                        body_colors.entry(bid).or_insert(rgb);
                    }
                    AttributeOwner::Face(fid) => {
                        face_colors.entry(fid).or_insert(rgb);
                    }
                    _ => {}
                }
            }
        }

        Self {
            brep,
            out: String::with_capacity(brep.faces.len().saturating_mul(1024).max(8192)),
            next_id: 1,
            app_ctx: 0,
            prod_ctx: 0,
            pdc: 0,
            geom_ctx: 0,
            origin_ax2: 0,
            vertex_cache: HashMap::new(),
            edge_cache: HashMap::new(),
            surface_cache: HashMap::new(),
            curve_cache: HashMap::new(),
            style_cache: HashMap::new(),
            styled_items: Vec::new(),
            body_names,
            assy_names,
            inst_names,
            body_colors,
            face_colors,
        }
    }

    fn emit(&mut self, body: &str) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        let _ = writeln!(self.out, "#{id}={body};");
        id
    }

    fn pt(&mut self, v: Vector3) -> u32 {
        let s = format!(
            "CARTESIAN_POINT('',({},{},{}))",
            fmt_f(v.x),
            fmt_f(v.y),
            fmt_f(v.z)
        );
        self.emit(&s)
    }

    fn dir(&mut self, v: Vector3) -> u32 {
        let u = norm(v);
        let s = format!(
            "DIRECTION('',({},{},{}))",
            fmt_f(u.x),
            fmt_f(u.y),
            fmt_f(u.z)
        );
        self.emit(&s)
    }

    fn ax1(&mut self, origin: Vector3, axis: Vector3) -> u32 {
        let p = self.pt(origin);
        let d = self.dir(axis);
        self.emit(&format!("AXIS1_PLACEMENT('',#{p},#{d})"))
    }

    fn ax2(&mut self, origin: Vector3, axis: Vector3, ref_dir: Vector3) -> u32 {
        let p = self.pt(origin);
        let z = self.dir(axis);
        let x = self.dir(ortho_ref(axis, ref_dir));
        self.emit(&format!("AXIS2_PLACEMENT_3D('',#{p},#{z},#{x})"))
    }

    fn style_for(&mut self, rgb: Rgb) -> u32 {
        if let Some(&id) = self.style_cache.get(&rgb) {
            return id;
        }
        let col = self.emit(&format!(
            "COLOUR_RGB('',{},{},{})",
            fmt_f(f64::from(rgb[0]) / 255.0),
            fmt_f(f64::from(rgb[1]) / 255.0),
            fmt_f(f64::from(rgb[2]) / 255.0),
        ));
        let fasc = self.emit(&format!("FILL_AREA_STYLE_COLOUR('',#{col})"));
        let fas = self.emit(&format!("FILL_AREA_STYLE('',(#{fasc}))"));
        let ssfa = self.emit(&format!("SURFACE_STYLE_FILL_AREA(#{fas})"));
        let sss = self.emit(&format!("SURFACE_SIDE_STYLE('',(#{ssfa}))"));
        let ssu = self.emit(&format!("SURFACE_STYLE_USAGE(.BOTH.,#{sss})"));
        let psa = self.emit(&format!("PRESENTATION_STYLE_ASSIGNMENT((#{ssu}))"));
        self.style_cache.insert(rgb, psa);
        psa
    }

    fn attach_color(&mut self, item_id: u32, rgb: Rgb) {
        let psa = self.style_for(rgb);
        let si = self.emit(&format!("STYLED_ITEM('',(#{psa}),#{item_id})"));
        self.styled_items.push(si);
    }

    fn write_header(&mut self) {
        self.out.push_str(
            "ISO-10303-21;\n\
             HEADER;\n\
             FILE_DESCRIPTION(('OmniLook Parasolid conversion'),'2;1');\n\
             FILE_NAME('model.stp','2026-01-01T00:00:00',(''),(''),'OmniLook','OmniLook','');\n\
             FILE_SCHEMA(('AUTOMOTIVE_DESIGN { 1 0 10303 214 1 1 1 1 }'));\n\
             ENDSEC;\n\
             DATA;\n",
        );
        self.app_ctx = self.emit("APPLICATION_CONTEXT('automotive design')");
        self.emit(&format!(
            "APPLICATION_PROTOCOL_DEFINITION('international standard','automotive_design',2000,#{})",
            self.app_ctx
        ));
        self.prod_ctx = self.emit(&format!(
            "PRODUCT_CONTEXT('',#{},'mechanical')",
            self.app_ctx
        ));
        self.pdc = self.emit(&format!(
            "PRODUCT_DEFINITION_CONTEXT('part definition',#{},'design')",
            self.app_ctx
        ));
        let u_len = self.emit("(LENGTH_UNIT()NAMED_UNIT(*)SI_UNIT($,.METRE.))");
        let u_ang = self.emit("(NAMED_UNIT(*)PLANE_ANGLE_UNIT()SI_UNIT($,.RADIAN.))");
        let u_sol = self.emit("(NAMED_UNIT(*)SI_UNIT($,.STERADIAN.)SOLID_ANGLE_UNIT())");
        let unc = self.emit(&format!(
            "UNCERTAINTY_MEASURE_WITH_UNIT(LENGTH_MEASURE(1.E-07),#{u_len},'distance_accuracy_value','confusion accuracy')"
        ));
        self.geom_ctx = self.emit(&format!(
            "(GEOMETRIC_REPRESENTATION_CONTEXT(3)GLOBAL_UNCERTAINTY_ASSIGNED_CONTEXT((#{unc}))GLOBAL_UNIT_ASSIGNED_CONTEXT((#{u_len},#{u_ang},#{u_sol}))REPRESENTATION_CONTEXT('Context #1','3D Context with UNIT and UNCERTAINTY'))"
        ));
        self.origin_ax2 = self.ax2(
            Vector3 {
                x: 0.0,
                y: 0.0,
                z: 0.0,
            },
            Vector3 {
                x: 0.0,
                y: 0.0,
                z: 1.0,
            },
            Vector3 {
                x: 1.0,
                y: 0.0,
                z: 0.0,
            },
        );
    }

    fn vertex(&mut self, vid: BrepId) -> Option<u32> {
        if let Some(&id) = self.vertex_cache.get(&vid) {
            return Some(id);
        }
        let v = self.brep.vertices.get(vid as usize)?;
        let p = self.brep.points.get(v.point as usize)?;
        let pt = self.pt(p.position);
        let id = self.emit(&format!("VERTEX_POINT('',#{pt})"));
        self.vertex_cache.insert(vid, id);
        Some(id)
    }

    fn curve(&mut self, cid: BrepId, depth: u8) -> Option<(u32, bool)> {
        if depth > 8 {
            return None;
        }
        if let Some(&res) = self.curve_cache.get(&cid) {
            return Some(res);
        }
        let c = self.brep.curves.get(cid as usize)?;
        let own_pos = c.sense != Sense::Negative;
        let (id, pos) = match &c.kind {
            CurveKind::Line { point, direction } => {
                let p = self.pt(*point);
                let d = self.dir(*direction);
                let v = self.emit(&format!("VECTOR('',#{d},1.)"));
                (self.emit(&format!("LINE('',#{p},#{v})")), own_pos)
            }
            CurveKind::Circle {
                center,
                normal,
                x_axis,
                radius,
            } => {
                let ax = self.ax2(*center, *normal, *x_axis);
                (
                    self.emit(&format!("CIRCLE('',#{ax},{})", fmt_f(*radius))),
                    own_pos,
                )
            }
            CurveKind::Ellipse {
                center,
                normal,
                x_axis,
                major_radius,
                minor_radius,
            } => {
                let ax = self.ax2(*center, *normal, *x_axis);
                (
                    self.emit(&format!(
                        "ELLIPSE('',#{ax},{},{})",
                        fmt_f(*major_radius),
                        fmt_f(*minor_radius)
                    )),
                    own_pos,
                )
            }
            CurveKind::Parabola {
                origin,
                normal,
                x_axis,
                focal_length,
            } => {
                let ax = self.ax2(*origin, *normal, *x_axis);
                (
                    self.emit(&format!("PARABOLA('',#{ax},{})", fmt_f(*focal_length))),
                    own_pos,
                )
            }
            CurveKind::Hyperbola {
                origin,
                normal,
                x_axis,
                transverse_radius,
                conjugate_radius,
            } => {
                let ax = self.ax2(*origin, *normal, *x_axis);
                (
                    self.emit(&format!(
                        "HYPERBOLA('',#{ax},{},{})",
                        fmt_f(*transverse_radius),
                        fmt_f(*conjugate_radius)
                    )),
                    own_pos,
                )
            }
            CurveKind::Trimmed { basis_curve, .. } => {
                let (bid, bpos) = self.curve(*basis_curve, depth + 1)?;
                (bid, bpos == own_pos)
            }
            CurveKind::SurfaceParametric {
                original_curve: Some(orig),
                ..
            } => {
                let (oid, opos) = self.curve(*orig, depth + 1)?;
                (oid, opos == own_pos)
            }
            CurveKind::Intersection {
                start_points,
                chart_points,
                end_points,
                ..
            } => {
                let mut pts = Vec::new();
                if let Some(&p) = start_points.first() {
                    pts.push(p);
                }
                for &p in chart_points {
                    if pts.last().is_none_or(|&prev| dist_sq(prev, p) > 1e-18) {
                        pts.push(p);
                    }
                }
                if let Some(&p) = end_points.first()
                    && pts.last().is_none_or(|&prev| dist_sq(prev, p) > 1e-18)
                {
                    pts.push(p);
                }
                if pts.len() < 2 {
                    return None;
                }
                let ids: Vec<String> = pts
                    .into_iter()
                    .map(|p| format!("#{}", self.pt(p)))
                    .collect();
                (
                    self.emit(&format!("POLYLINE('',({}))", ids.join(","))),
                    own_pos,
                )
            }
            CurveKind::Nurbs(n) => (self.nurbs_curve(n)?, own_pos),
            CurveKind::SurfaceParametric {
                original_curve: None,
                ..
            }
            | CurveKind::Unsupported { .. } => return None,
        };
        self.curve_cache.insert(cid, (id, pos));
        Some((id, pos))
    }

    fn nurbs_curve(&mut self, n: &NurbsCurve) -> Option<u32> {
        if n.control_vertices.is_empty() || n.knots.len() != n.knot_multiplicities.len() {
            return None;
        }
        let mut pts = Vec::with_capacity(n.control_vertices.len());
        let mut weights = Vec::with_capacity(n.control_vertices.len());
        for cv in &n.control_vertices {
            if n.rational && cv.len() >= 4 {
                let w = if cv[3].abs() > 1e-15 { cv[3] } else { 1.0 };
                pts.push(self.pt(Vector3 {
                    x: cv[0] / w,
                    y: cv[1] / w,
                    z: cv[2] / w,
                }));
                weights.push(w);
            } else if cv.len() >= 3 {
                pts.push(self.pt(Vector3 {
                    x: cv[0],
                    y: cv[1],
                    z: cv[2],
                }));
                weights.push(1.0);
            } else {
                return None;
            }
        }
        let pts_s = join_refs(&pts);
        let mults_s = n
            .knot_multiplicities
            .iter()
            .map(|m| m.to_string())
            .collect::<Vec<_>>()
            .join(",");
        let knots_s = n
            .knots
            .iter()
            .map(|&k| fmt_f(k))
            .collect::<Vec<_>>()
            .join(",");
        let closed = if n.closed { ".T." } else { ".F." };
        if n.rational {
            let ws = weights
                .iter()
                .map(|&w| fmt_f(w))
                .collect::<Vec<_>>()
                .join(",");
            Some(self.emit(&format!(
                "(BOUNDED_CURVE()B_SPLINE_CURVE({},({pts_s}),.UNSPECIFIED.,{closed},.F.)B_SPLINE_CURVE_WITH_KNOTS(({mults_s}),({knots_s}),.UNSPECIFIED.)CURVE()GEOMETRIC_REPRESENTATION_ITEM()RATIONAL_B_SPLINE_CURVE(({ws}))REPRESENTATION_ITEM(''))",
                n.degree
            )))
        } else {
            Some(self.emit(&format!(
                "B_SPLINE_CURVE_WITH_KNOTS('',{},({pts_s}),.UNSPECIFIED.,{closed},.F.,({mults_s}),({knots_s}),.UNSPECIFIED.)",
                n.degree
            )))
        }
    }

    fn surface(&mut self, sid: BrepId, depth: u8) -> Option<(u32, bool)> {
        if depth > 8 {
            return None;
        }
        if let Some(&res) = self.surface_cache.get(&sid) {
            return Some(res);
        }
        let s = self.brep.surfaces.get(sid as usize)?;
        let own_pos = s.sense != Sense::Negative;
        let (id, pos) = match &s.kind {
            SurfaceKind::Plane {
                point,
                normal,
                x_axis,
            } => {
                let ax = self.ax2(*point, *normal, *x_axis);
                (self.emit(&format!("PLANE('',#{ax})")), own_pos)
            }
            SurfaceKind::Cylinder {
                point,
                axis,
                radius,
                x_axis,
            } => {
                let ax = self.ax2(*point, *axis, *x_axis);
                (
                    self.emit(&format!("CYLINDRICAL_SURFACE('',#{ax},{})", fmt_f(*radius))),
                    own_pos,
                )
            }
            SurfaceKind::Cone {
                point,
                axis,
                radius,
                sin_half_angle,
                cos_half_angle,
                x_axis,
            } => {
                // Parasolid cone narrows along +axis; STEP CONICAL_SURFACE widens along +axis.
                let neg_axis = Vector3 {
                    x: -axis.x,
                    y: -axis.y,
                    z: -axis.z,
                };
                let ax = self.ax2(*point, neg_axis, *x_axis);
                let half_angle = sin_half_angle.atan2(*cos_half_angle).abs();
                (
                    self.emit(&format!(
                        "CONICAL_SURFACE('',#{ax},{},{})",
                        fmt_f(*radius),
                        fmt_f(half_angle)
                    )),
                    own_pos,
                )
            }
            SurfaceKind::Sphere {
                center,
                radius,
                axis,
                x_axis,
            } => {
                let ax = self.ax2(*center, *axis, *x_axis);
                (
                    self.emit(&format!("SPHERICAL_SURFACE('',#{ax},{})", fmt_f(*radius))),
                    own_pos,
                )
            }
            SurfaceKind::Torus {
                center,
                axis,
                major_radius,
                minor_radius,
                x_axis,
            } => {
                let ax = self.ax2(*center, *axis, *x_axis);
                (
                    self.emit(&format!(
                        "TOROIDAL_SURFACE('',#{ax},{},{})",
                        fmt_f(*major_radius),
                        fmt_f(*minor_radius)
                    )),
                    own_pos,
                )
            }
            SurfaceKind::Swept { section, direction } => {
                let (c, cpos) = self.curve(*section, 0)?;
                let d = self.dir(*direction);
                let v = self.emit(&format!("VECTOR('',#{d},1.)"));
                (
                    self.emit(&format!("SURFACE_OF_LINEAR_EXTRUSION('',#{c},#{v})")),
                    own_pos == cpos,
                )
            }
            SurfaceKind::Spun {
                profile,
                base,
                axis,
                ..
            } => {
                let (c, cpos) = self.curve(*profile, 0)?;
                let ax = self.ax1(*base, *axis);
                (
                    self.emit(&format!("SURFACE_OF_REVOLUTION('',#{c},#{ax})")),
                    own_pos == cpos,
                )
            }
            SurfaceKind::Offset {
                basis_surface,
                offset,
            } => {
                let (base, bpos) = self.surface(*basis_surface, depth + 1)?;
                let signed_off = if bpos { *offset } else { -*offset };
                (
                    self.emit(&format!(
                        "OFFSET_SURFACE('',#{base},{},.F.)",
                        fmt_f(signed_off)
                    )),
                    own_pos == bpos,
                )
            }
            SurfaceKind::Nurbs(n) => (self.nurbs_surface(n)?, own_pos),
            SurfaceKind::BlendedEdge { .. }
            | SurfaceKind::BlendBoundary { .. }
            | SurfaceKind::Mesh(_)
            | SurfaceKind::Unsupported { .. } => return None,
        };
        self.surface_cache.insert(sid, (id, pos));
        Some((id, pos))
    }

    fn nurbs_surface(&mut self, n: &NurbsSurface) -> Option<u32> {
        let nu = n.u_control_vertex_count as usize;
        let nv = n.v_control_vertex_count as usize;
        if nu == 0
            || nv == 0
            || n.control_vertices.len() < nu * nv
            || n.u_knots.len() != n.u_knot_multiplicities.len()
            || n.v_knots.len() != n.v_knot_multiplicities.len()
        {
            return None;
        }
        let mut rows = Vec::with_capacity(nu);
        let mut w_rows = Vec::with_capacity(nu);
        for u in 0..nu {
            let mut row = Vec::with_capacity(nv);
            let mut w_row = Vec::with_capacity(nv);
            for v in 0..nv {
                let cv = &n.control_vertices[u * nv + v];
                if n.rational && cv.len() >= 4 {
                    let w = if cv[3].abs() > 1e-15 { cv[3] } else { 1.0 };
                    row.push(self.pt(Vector3 {
                        x: cv[0] / w,
                        y: cv[1] / w,
                        z: cv[2] / w,
                    }));
                    w_row.push(w);
                } else if cv.len() >= 3 {
                    row.push(self.pt(Vector3 {
                        x: cv[0],
                        y: cv[1],
                        z: cv[2],
                    }));
                    w_row.push(1.0);
                } else {
                    return None;
                }
            }
            rows.push(format!("({})", join_refs(&row)));
            w_rows.push(format!(
                "({})",
                w_row
                    .iter()
                    .map(|&w| fmt_f(w))
                    .collect::<Vec<_>>()
                    .join(",")
            ));
        }
        let grid_s = rows.join(",");
        let um = n
            .u_knot_multiplicities
            .iter()
            .map(|m| m.to_string())
            .collect::<Vec<_>>()
            .join(",");
        let vm = n
            .v_knot_multiplicities
            .iter()
            .map(|m| m.to_string())
            .collect::<Vec<_>>()
            .join(",");
        let uk = n
            .u_knots
            .iter()
            .map(|&k| fmt_f(k))
            .collect::<Vec<_>>()
            .join(",");
        let vk = n
            .v_knots
            .iter()
            .map(|&k| fmt_f(k))
            .collect::<Vec<_>>()
            .join(",");
        let uc = if n.u_closed { ".T." } else { ".F." };
        let vc = if n.v_closed { ".T." } else { ".F." };
        if n.rational {
            let ws = w_rows.join(",");
            Some(self.emit(&format!(
                "(BOUNDED_SURFACE()B_SPLINE_SURFACE({},{},({grid_s}),.UNSPECIFIED.,{uc},{vc},.F.)B_SPLINE_SURFACE_WITH_KNOTS(({um}),({vm}),({uk}),({vk}),.UNSPECIFIED.)GEOMETRIC_REPRESENTATION_ITEM()RATIONAL_B_SPLINE_SURFACE(({ws}))REPRESENTATION_ITEM('')SURFACE())",
                n.u_degree, n.v_degree
            )))
        } else {
            Some(self.emit(&format!(
                "B_SPLINE_SURFACE_WITH_KNOTS('',{},{},({grid_s}),.UNSPECIFIED.,{uc},{vc},.F.,({um}),({vm}),({uk}),({vk}),.UNSPECIFIED.)",
                n.u_degree, n.v_degree
            )))
        }
    }

    fn ring_vertex_for_curve(&mut self, cid: BrepId) -> Option<u32> {
        let c = self.brep.curves.get(cid as usize)?;
        let pos = match &c.kind {
            CurveKind::Circle {
                center,
                x_axis,
                radius,
                ..
            } => {
                let x = norm(*x_axis);
                Vector3 {
                    x: center.x + x.x * radius,
                    y: center.y + x.y * radius,
                    z: center.z + x.z * radius,
                }
            }
            CurveKind::Ellipse {
                center,
                x_axis,
                major_radius,
                ..
            } => {
                let x = norm(*x_axis);
                Vector3 {
                    x: center.x + x.x * major_radius,
                    y: center.y + x.y * major_radius,
                    z: center.z + x.z * major_radius,
                }
            }
            CurveKind::Trimmed { start_point, .. } => *start_point,
            CurveKind::Nurbs(n) => {
                let cv = n.control_vertices.first()?;
                if n.rational && cv.len() >= 4 && cv[3].abs() > 1e-15 {
                    Vector3 {
                        x: cv[0] / cv[3],
                        y: cv[1] / cv[3],
                        z: cv[2] / cv[3],
                    }
                } else if cv.len() >= 3 {
                    Vector3 {
                        x: cv[0],
                        y: cv[1],
                        z: cv[2],
                    }
                } else {
                    return None;
                }
            }
            CurveKind::Intersection {
                start_points,
                chart_points,
                ..
            } => *start_points.first().or_else(|| chart_points.first())?,
            _ => return None,
        };
        let pt = self.pt(pos);
        Some(self.emit(&format!("VERTEX_POINT('',#{pt})")))
    }

    fn edge_curve(&mut self, eid: BrepId) -> Option<u32> {
        if let Some(&id) = self.edge_cache.get(&eid) {
            return Some(id);
        }
        let e: &Edge = self.brep.edges.get(eid as usize)?;
        let cid = e.curve.or_else(|| {
            e.half_edges
                .iter()
                .filter_map(|&hid| self.brep.half_edges.get(hid as usize)?.curve)
                .next()
        });

        let (v1, v2) = match (e.start_vertex, e.end_vertex) {
            (Some(sv), Some(ev)) => (self.vertex(sv)?, self.vertex(ev)?),
            _ => {
                let v = self.ring_vertex_for_curve(cid?)?;
                (v, v)
            }
        };

        let (geom, geom_pos) = cid.and_then(|c| self.curve(c, 0)).or_else(|| {
            let sv = self.brep.vertices.get(e.start_vertex? as usize)?;
            let ev = self.brep.vertices.get(e.end_vertex? as usize)?;
            let p0 = self.brep.points.get(sv.point as usize)?.position;
            let p1 = self.brep.points.get(ev.point as usize)?.position;
            let d = Vector3 {
                x: p1.x - p0.x,
                y: p1.y - p0.y,
                z: p1.z - p0.z,
            };
            let pt = self.pt(p0);
            let dir = self.dir(d);
            let vec = self.emit(&format!("VECTOR('',#{dir},1.)"));
            Some((self.emit(&format!("LINE('',#{pt},#{vec})")), true))
        })?;

        let ec_sense = if geom_pos { ".T." } else { ".F." };
        let ec = self.emit(&format!("EDGE_CURVE('',#{v1},#{v2},#{geom},{ec_sense})"));
        self.edge_cache.insert(eid, ec);
        Some(ec)
    }

    fn face(&mut self, fid: BrepId) -> Option<u32> {
        let f: &Face = self.brep.faces.get(fid as usize)?;
        let sid = f.surface?;
        let (surf, surf_pos) = self.surface(sid, 0)?;

        let mut bounds = Vec::with_capacity(f.loops.len());
        for &lid in &f.loops {
            let Some(lp) = self.brep.loops.get(lid as usize) else {
                continue;
            };
            let mut oedges = Vec::with_capacity(lp.half_edges.len());
            for &hid in &lp.half_edges {
                let Some(he) = self.brep.half_edges.get(hid as usize) else {
                    continue;
                };
                if he.dummy {
                    continue;
                }
                let Some(eid) = he.edge else {
                    continue;
                };
                let Some(ec) = self.edge_curve(eid) else {
                    continue;
                };
                let orient = if he.sense == Sense::Negative {
                    ".F."
                } else {
                    ".T."
                };
                oedges.push(self.emit(&format!("ORIENTED_EDGE('',*,*,#{ec},{orient})")));
            }
            if oedges.is_empty() {
                continue;
            }
            let el = self.emit(&format!("EDGE_LOOP('',({}))", join_refs(&oedges)));
            bounds.push(self.emit(&format!("FACE_BOUND('',#{el},.T.)")));
        }

        if bounds.is_empty() {
            return None;
        }
        let same_sense = (f.sense != Sense::Negative) == surf_pos;
        let ss = if same_sense { ".T." } else { ".F." };
        Some(self.emit(&format!(
            "ADVANCED_FACE('',({}),#{surf},{ss})",
            join_refs(&bounds)
        )))
    }

    fn make_product(&mut self, name: &str) -> (u32, u32) {
        let ns = step_str(name);
        let prod = self.emit(&format!("PRODUCT({ns},{ns},'',(#{}))", self.prod_ctx));
        let pdf = self.emit(&format!("PRODUCT_DEFINITION_FORMATION('','',#{prod})"));
        let pd = self.emit(&format!(
            "PRODUCT_DEFINITION('design','',#{pdf},#{})",
            self.pdc
        ));
        let pds = self.emit(&format!("PRODUCT_DEFINITION_SHAPE('','',#{pd})"));
        (pd, pds)
    }

    fn emit_body(&mut self, body: &Body) -> Option<(u32, u32)> {
        let name = self
            .body_names
            .get(&body.id)
            .cloned()
            .unwrap_or_else(|| format!("Part {}", body.id + 1));
        let mut solid_shells = Vec::new();
        let mut open_shells = Vec::new();
        let mut body_faces_with_step = Vec::new();

        for &rid in &body.regions {
            let Some(reg) = self.brep.regions.get(rid as usize) else {
                continue;
            };
            if body.kind == BodyKind::Solid && reg.kind != RegionKind::Solid {
                continue;
            }
            for &shid in &reg.shells {
                let Some(sh) = self.brep.shells.get(shid as usize) else {
                    continue;
                };
                let mut seen = HashSet::new();
                let mut face_ids = Vec::new();
                for &fid in sh.back_faces.iter().chain(sh.front_faces.iter()) {
                    if !seen.insert(fid) {
                        continue;
                    }
                    if let Some(af) = self.face(fid) {
                        face_ids.push(af);
                        body_faces_with_step.push((fid, af));
                    }
                }
                if face_ids.is_empty() {
                    continue;
                }
                if body.kind == BodyKind::Solid {
                    solid_shells
                        .push(self.emit(&format!("CLOSED_SHELL('',({}))", join_refs(&face_ids))));
                } else {
                    open_shells
                        .push(self.emit(&format!("OPEN_SHELL('',({}))", join_refs(&face_ids))));
                }
            }
        }

        let mut rep_items = Vec::new();
        let is_solid = !solid_shells.is_empty();
        if is_solid {
            for cs in solid_shells {
                rep_items.push(self.emit(&format!("MANIFOLD_SOLID_BREP('',#{cs})")));
            }
        } else if !open_shells.is_empty() {
            rep_items.push(self.emit(&format!(
                "SHELL_BASED_SURFACE_MODEL('',({}))",
                join_refs(&open_shells)
            )));
        } else {
            return None;
        }

        // Attach colour: uniform body colour if all coloured faces match, else per-face.
        let mut unique_colors = HashSet::new();
        for &(fid, _) in &body_faces_with_step {
            if let Some(&rgb) = self.face_colors.get(&fid) {
                unique_colors.insert(rgb);
            }
        }
        if unique_colors.len() == 1 {
            let rgb = *unique_colors.iter().next().unwrap();
            for &item in &rep_items {
                self.attach_color(item, rgb);
            }
        } else if unique_colors.len() > 1 {
            for &(fid, af) in &body_faces_with_step {
                if let Some(&rgb) = self.face_colors.get(&fid) {
                    self.attach_color(af, rgb);
                }
            }
        } else if let Some(&rgb) = self.body_colors.get(&body.id) {
            for &item in &rep_items {
                self.attach_color(item, rgb);
            }
        }

        let (pd, pds) = self.make_product(&name);
        let ns = step_str(&name);
        let mut items_all = rep_items;
        items_all.push(self.origin_ax2);
        let rep_kind = if is_solid {
            "ADVANCED_BREP_SHAPE_REPRESENTATION"
        } else {
            "MANIFOLD_SURFACE_SHAPE_REPRESENTATION"
        };
        let sr = self.emit(&format!(
            "{rep_kind}({ns},({}),#{})",
            join_refs(&items_all),
            self.geom_ctx
        ));
        self.emit(&format!("SHAPE_DEFINITION_REPRESENTATION(#{pds},#{sr})"));
        Some((pd, sr))
    }

    fn transform_ax2(&mut self, t: Option<&Transform>) -> u32 {
        let Some(t) = t else {
            return self.origin_ax2;
        };
        // Transform maps x -> (R * x + translation) * scale.
        let origin = Vector3 {
            x: t.translation.x * t.scale,
            y: t.translation.y * t.scale,
            z: t.translation.z * t.scale,
        };
        let x_col = Vector3 {
            x: t.rotation[0][0],
            y: t.rotation[1][0],
            z: t.rotation[2][0],
        };
        let z_col = Vector3 {
            x: t.rotation[0][2],
            y: t.rotation[1][2],
            z: t.rotation[2][2],
        };
        self.ax2(origin, z_col, x_col)
    }

    fn write_all(&mut self) {
        self.write_header();

        let mut body_reps: BTreeMap<BrepId, (u32, u32)> = BTreeMap::new();
        for body in &self.brep.bodies {
            if let Some(pair) = self.emit_body(body) {
                body_reps.insert(body.id, pair);
            }
        }

        // Create product + shape representation for each assembly.
        let mut assy_reps: BTreeMap<BrepId, (u32, u32)> = BTreeMap::new();
        for assy in &self.brep.assemblies {
            let name = self
                .assy_names
                .get(&assy.id)
                .filter(|s| !s.is_empty())
                .cloned()
                .unwrap_or_else(|| format!("Assembly {}", assy.id + 1));
            let (pd, pds) = self.make_product(&name);
            let ns = step_str(&name);
            let sr = self.emit(&format!(
                "SHAPE_REPRESENTATION({ns},(#{}),#{})",
                self.origin_ax2, self.geom_ctx
            ));
            self.emit(&format!("SHAPE_DEFINITION_REPRESENTATION(#{pds},#{sr})"));
            assy_reps.insert(assy.id, (pd, sr));
        }

        // Link assembly instances.
        for inst in &self.brep.instances {
            if inst.negative {
                continue;
            }
            let Some(&(parent_pd, parent_sr)) = assy_reps.get(&inst.assembly) else {
                continue;
            };
            let child = match inst.part {
                InstancePart::Body(bid) => body_reps.get(&bid).copied(),
                InstancePart::Assembly(aid) => assy_reps.get(&aid).copied(),
            };
            let Some((child_pd, child_sr)) = child else {
                continue;
            };
            let inst_name = self
                .inst_names
                .get(&inst.id)
                .cloned()
                .unwrap_or_else(|| format!("NAUO{}", inst.id + 1));
            let ns = step_str(&inst_name);
            let target_ax2 = self.transform_ax2(inst.transform.as_ref());
            let idt = self.emit(&format!(
                "ITEM_DEFINED_TRANSFORMATION('','',#{},#{target_ax2})",
                self.origin_ax2
            ));
            let nauo = self.emit(&format!(
                "NEXT_ASSEMBLY_USAGE_OCCURRENCE({ns},{ns},'',#{parent_pd},#{child_pd},$)"
            ));
            let pds = self.emit(&format!("PRODUCT_DEFINITION_SHAPE('','',#{nauo})"));
            let rr = self.emit(&format!(
                "(REPRESENTATION_RELATIONSHIP('','',#{child_sr},#{parent_sr})REPRESENTATION_RELATIONSHIP_WITH_TRANSFORMATION(#{idt})SHAPE_REPRESENTATION_RELATIONSHIP())"
            ));
            self.emit(&format!(
                "CONTEXT_DEPENDENT_SHAPE_REPRESENTATION(#{rr},#{pds})"
            ));
        }

        if !self.styled_items.is_empty() {
            let items = join_refs(&self.styled_items);
            self.emit(&format!(
                "MECHANICAL_DESIGN_GEOMETRIC_PRESENTATION_REPRESENTATION('',({items}),#{})",
                self.geom_ctx
            ));
        }

        self.out.push_str("ENDSEC;\nEND-ISO-10303-21;\n");
    }
}

fn emit_step(brep: &BrepModel) -> String {
    let mut w = StepWriter::new(brep);
    w.write_all();
    w.out
}

fn dist_sq(a: Vector3, b: Vector3) -> f64 {
    let dx = a.x - b.x;
    let dy = a.y - b.y;
    let dz = a.z - b.z;
    dx * dx + dy * dy + dz * dz
}

fn join_refs(ids: &[u32]) -> String {
    let mut out = String::with_capacity(ids.len() * 8);
    for (i, id) in ids.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(out, "#{id}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_parasolid_extensions_and_headers() {
        assert!(is_parasolid_ext("x_t"));
        assert!(is_parasolid_ext("x_b"));
        assert!(is_parasolid_ext("xmt_txt"));
        assert!(is_parasolid_ext("xmt_bin"));
        assert!(!is_parasolid_ext("step"));
        assert!(looks_like_parasolid(b"**PARASOLID !\"#$%"));
        assert!(looks_like_parasolid(b"MC=AMD64;SCH_3000310_30000"));
        assert!(!looks_like_parasolid(b"ISO-10303-21;"));
    }

    #[test]
    fn encodes_step_names_with_utf16_escapes() {
        assert_eq!(step_str("Part-1"), "'Part-1'");
        assert_eq!(step_str("旋转台"), "'\\X2\\65CB8F6C53F0\\X0\\'");
    }
}
