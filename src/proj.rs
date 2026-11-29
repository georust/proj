use libc::c_int;
use libc::{c_char, c_double};
use proj_sys::{
    PJ_AREA, PJ_COMPARISON_CRITERION_PJ_COMP_EQUIVALENT,
    PJ_COMPARISON_CRITERION_PJ_COMP_EQUIVALENT_EXCEPT_AXIS_ORDER_GEOGCRS,
    PJ_COMPARISON_CRITERION_PJ_COMP_STRICT, PJ_CONTEXT, PJ_COORD, PJ_DIRECTION_PJ_FWD,
    PJ_DIRECTION_PJ_INV, PJ_INFO, PJ_LPZT, PJ_OBJ_LIST, PJ_WKT_TYPE_PJ_WKT1_ESRI,
    PJ_WKT_TYPE_PJ_WKT1_GDAL, PJ_WKT_TYPE_PJ_WKT2_2015, PJ_WKT_TYPE_PJ_WKT2_2015_SIMPLIFIED,
    PJ_WKT_TYPE_PJ_WKT2_2019, PJ_WKT_TYPE_PJ_WKT2_2019_SIMPLIFIED, PJ_XYZT, PJconsts,
    proj_area_create, proj_area_destroy, proj_area_set_bbox, proj_as_projjson, proj_as_wkt,
    proj_context_errno, proj_context_get_url_endpoint, proj_context_is_network_enabled,
    proj_context_set_search_paths, proj_context_set_url_endpoint, proj_coordinate_metadata_create,
    proj_coordinate_metadata_get_epoch, proj_create, proj_create_crs_to_crs,
    proj_create_crs_to_crs_from_pj, proj_destroy, proj_errno_string, proj_get_area_of_use,
    proj_get_id_auth_name, proj_get_id_code, proj_grid_cache_set_enable, proj_identify, proj_info,
    proj_int_list_destroy, proj_is_equivalent_to_with_ctx, proj_list_destroy, proj_list_get,
    proj_list_get_count, proj_normalize_for_visualization, proj_pj_info, proj_trans,
    proj_trans_array, proj_trans_bounds,
};
use std::{
    convert, ffi,
    fmt::{self, Debug},
    ptr, str,
};

use crate::context::{Context, ProjContext, thread_local_context};
use crate::cstring_array::CStringArray;

#[cfg(feature = "network")]
use proj_sys::proj_context_set_enable_network;

use proj_sys::{proj_errno, proj_errno_reset};

use std::ffi::CStr;
use std::ffi::CString;
use std::mem::MaybeUninit;
use std::path::Path;
use thiserror::Error;

#[cfg(feature = "geo-types")]
use geo_types::CoordFloat;
#[cfg(not(feature = "geo-types"))]
use num_traits::{Num, Float, NumCast};
#[cfg(not(feature = "geo-types"))]
pub trait CoordFloat: Float + Num + Copy + NumCast + PartialOrd + PartialOrd + Debug + Default {}
#[cfg(not(feature = "geo-types"))]
impl<T: Float + Num + Copy + NumCast + PartialOrd + PartialOrd + Debug + Default> CoordFloat for T {}


pub trait CoordinateType: CoordFloat {}
impl<T: CoordFloat> CoordinateType for T {}

/// An error number returned from a PROJ call.
pub(crate) struct Errno(pub libc::c_int);

impl Errno {
    /// Return the error message associated with the error number.
    pub fn message(&self, context: *mut PJ_CONTEXT) -> String {
        let ptr = unsafe { proj_sys::proj_context_errno_string(context, self.0) };
        if ptr.is_null() {
            panic!("PROJ did not supply an error")
        } else {
            unsafe { _string(ptr).expect("PROJ provided an invalid error string") }
        }
    }
}

/// Construct a `Result` from the result of a `proj_create*` call.
fn result_from_create<T>(context: *mut PJ_CONTEXT, ptr: *mut T) -> Result<*mut T, Errno> {
    if ptr.is_null() {
        Err(Errno(unsafe { proj_context_errno(context) }))
    } else {
        Ok(ptr)
    }
}

/// A point in two or three dimensional space, with an optional time. The primary unit of
/// input/output for proj.
///
/// By default, any numeric `(x, y)`, `(x, y, z)` or `(x, y, z, t)` tuple implements `Coord`, but
/// you can conform your type to `Coord` to pass it directly into proj.
///
/// A two dimensional type implements [`x`](Self::x), [`y`](Self::y) and
/// [`from_xy`](Self::from_xy) only. Its Z input is zero, and the Z output is discarded.
///
/// A three dimensional type must also implement [`z`](Self::z) and [`from_xyz`](Self::from_xyz).
/// If it implements `z` but not `from_xyz`, the Z output is discarded.
///
/// A type that holds a time must also implement [`t`](Self::t) and
/// [`from_xyzt`](Self::from_xyzt). Time-dependent transformations, for example a Helmert
/// transformation with rates, use `t` as the coordinate epoch in decimal years.
///
/// See the [`geo-types` feature](#feature-flags) for interop with the [`geo-types`
/// crate](https://docs.rs/crate/geo-types)
pub trait Coord<T>
where
    T: CoordinateType,
{
    fn x(&self) -> T;
    fn y(&self) -> T;
    /// The Z component. The default is zero.
    fn z(&self) -> T {
        T::zero()
    }
    fn from_xy(x: T, y: T) -> Self;
    /// Construct a coordinate from X, Y and Z components. The default calls
    /// [`from_xy`](Self::from_xy) and discards `z`.
    fn from_xyz(x: T, y: T, _z: T) -> Self
    where
        Self: Sized,
    {
        Self::from_xy(x, y)
    }
    /// The time component, in decimal years. The default is infinity: PROJ then applies no
    /// time-dependent shift.
    fn t(&self) -> T {
        T::infinity()
    }
    /// Construct a coordinate from X, Y, Z and time components. The default calls
    /// [`from_xyz`](Self::from_xyz) and discards `t`.
    fn from_xyzt(x: T, y: T, z: T, _t: T) -> Self
    where
        Self: Sized,
    {
        Self::from_xyz(x, y, z)
    }
}

impl<T: CoordinateType> Coord<T> for (T, T) {
    fn x(&self) -> T {
        self.0
    }
    fn y(&self) -> T {
        self.1
    }
    fn from_xy(x: T, y: T) -> Self {
        (x, y)
    }
}

impl<T: CoordinateType> Coord<T> for (T, T, T) {
    fn x(&self) -> T {
        self.0
    }
    fn y(&self) -> T {
        self.1
    }
    fn z(&self) -> T {
        self.2
    }
    fn from_xy(x: T, y: T) -> Self {
        (x, y, T::zero())
    }
    fn from_xyz(x: T, y: T, z: T) -> Self {
        (x, y, z)
    }
}

impl<T: CoordinateType> Coord<T> for (T, T, T, T) {
    fn x(&self) -> T {
        self.0
    }
    fn y(&self) -> T {
        self.1
    }
    fn z(&self) -> T {
        self.2
    }
    fn t(&self) -> T {
        self.3
    }
    fn from_xy(x: T, y: T) -> Self {
        (x, y, T::zero(), T::infinity())
    }
    fn from_xyz(x: T, y: T, z: T) -> Self {
        (x, y, z, T::infinity())
    }
    fn from_xyzt(x: T, y: T, z: T, t: T) -> Self {
        (x, y, z, t)
    }
}

/// Errors originating in PROJ which can occur during projection and conversion
#[derive(Error, Debug)]
#[non_exhaustive]
pub enum ProjError {
    /// A projection error
    #[error("The projection failed with the following error: {0}")]
    Projection(String),
    /// A conversion error
    #[error("The conversion failed with the following error: {0}")]
    Conversion(String),
    /// An error that occurs when a path string originating in PROJ can't be converted to a CString
    #[error("Couldn't create a raw pointer from the string")]
    Creation(#[from] std::ffi::NulError),
    #[error("The projection area of use is unknown")]
    UnknownAreaOfUse,
    /// An error that occurs if a user-supplied path can't be converted into a string slice
    #[error("Couldn't convert path to slice")]
    Path,
    #[error("Couldn't convert bytes from PROJ to UTF-8")]
    Utf8Error(#[from] std::str::Utf8Error),
    #[error("Couldn't convert number to f64")]
    FloatConversion,
    #[error("Network download functionality could not be enabled")]
    Network,
    #[error("Could not set remote grid download callbacks")]
    RemoteCallbacks,
    #[error("Couldn't access the network")]
    #[cfg(feature = "network")]
    NetworkError(Box<ureq::Error>),
    #[error("Couldn't clone request")]
    RequestCloneError,
    #[error("Could not retrieve content length")]
    ContentLength,
    #[error("Couldn't retrieve header for key {0}")]
    HeaderError(String),
    #[cfg(feature = "network")]
    #[error("Couldn't read response to buffer")]
    ReadError(#[from] std::io::Error),
    #[error("A {0} error occurred for url {1} after {2} retries")]
    DownloadError(String, String, u8),
    #[error("The current definition could not be retrieved")]
    Definition,
    #[error("The definition could not be represented in the requested JSON format")]
    ExportToJson,
    #[error("The object could not be identified. It may not be a CRS")]
    Identify,
}

#[cfg(feature = "network")]
impl From<ureq::Error> for ProjError {
    fn from(e: ureq::Error) -> Self {
        Self::NetworkError(Box::new(e))
    }
}

#[derive(Error, Debug)]
pub enum ProjCreateError {
    #[error("A nul byte was found in the PROJ string definition or CRS argument: {0}")]
    ArgumentNulError(ffi::NulError),
    #[error("The underlying PROJ call failed: {0}")]
    ProjError(String),
    #[error(
        "Pipeline objects cannot be used to produce a MetadataObject. Try assigning the epoch to one of the input projections"
    )]
    MetadataObjectCreation,
}

#[derive(Debug)]
pub enum ComparisonCriterion {
    Strict,
    Equivalent,
    EquivalentExceptAxisOrder,
}

/// An authority name and code that identify a PROJ object, for example `EPSG:3035`.
///
/// The [`Display`](fmt::Display) form is `AUTH_NAME:CODE`, which [`Proj::new`] accepts.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Identifier {
    /// The authority name, for example `EPSG`.
    pub auth_name: String,
    /// The code in the authority, for example `3035`.
    pub code: String,
}

impl fmt::Display for Identifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.auth_name, self.code)
    }
}

/// The bounding box of an area of use
///
/// In the case of an area of use crossing the antimeridian (longitude +/- 180 degrees),
/// `west` must be greater than `east`.
#[derive(Copy, Clone, Debug)]
pub struct Area {
    pub north: f64,
    pub south: f64,
    pub east: f64,
    pub west: f64,
}

impl Area {
    /// Create a new Area
    ///
    /// **Note**: In the case of an area of use crossing the antimeridian (longitude +/- 180 degrees),
    /// `west` must be greater than `east`.
    pub fn new(west: f64, south: f64, east: f64, north: f64) -> Self {
        Area {
            west,
            south,
            east,
            north,
        }
    }
}

/// Easily get a String from the external library
pub(crate) unsafe fn _string(raw_ptr: *const c_char) -> Result<String, str::Utf8Error> {
    unsafe {
        assert!(!raw_ptr.is_null());
        let c_str = CStr::from_ptr(raw_ptr);
        Ok(str::from_utf8(c_str.to_bytes())?.to_string())
    }
}

/// Look up an error message using the error code
fn error_message(code: c_int) -> Result<String, str::Utf8Error> {
    unsafe {
        let rv = proj_errno_string(code);
        _string(rv)
    }
}

/// The result of `proj_identify`: a list of candidate CRSs and their confidence values.
///
/// Dropping an `IdentifyResult` releases both lists.
struct IdentifyResult {
    list: *mut PJ_OBJ_LIST,
    confidence: *mut c_int,
}

impl Drop for IdentifyResult {
    fn drop(&mut self) {
        unsafe {
            proj_int_list_destroy(self.confidence);
            proj_list_destroy(self.list);
        }
    }
}

/// A `PJ_AREA` for one `proj_create_crs_to_crs*` call.
///
/// PROJ reads the area only during that call and does not keep the pointer, so the area must
/// live only until the call returns.
struct ProjArea(*mut PJ_AREA);

impl ProjArea {
    fn new(area: Option<Area>) -> Self {
        let parea = unsafe { proj_area_create() };
        if let Some(area) = area {
            unsafe { proj_area_set_bbox(parea, area.west, area.south, area.east, area.north) };
        }
        ProjArea(parea)
    }

    fn as_ptr(&self) -> *mut PJ_AREA {
        self.0
    }
}

impl Drop for ProjArea {
    fn drop(&mut self) {
        unsafe { proj_area_destroy(self.0) };
    }
}

// These constructors consume the context, handing ownership to the `Proj` they create. They live
// here rather than in the `context` module because they build a `Proj` from its private fields.
impl ProjContext {
    /// Build a transformation object from a PROJ definition string (used by `Proj::new` and
    /// `ProjBuilder::proj`).
    fn transform_string(self, definition: &str) -> Result<Proj, ProjCreateError> {
        let ctx_ptr = self.as_ptr();
        let c_definition = CString::new(definition).map_err(ProjCreateError::ArgumentNulError)?;
        let ptr = result_from_create(ctx_ptr, unsafe {
            proj_create(ctx_ptr, c_definition.as_ptr())
        })
        .map_err(|e| ProjCreateError::ProjError(e.message(ctx_ptr)))?;
        Ok(Proj {
            c_proj: ptr,
            ctx: self,
        })
    }

    /// Build a transformation object that is a pipeline between two known CRSs (used by
    /// `Proj::new_known_crs` and `ProjBuilder::proj_known_crs`).
    fn transform_epsg(
        self,
        from: &str,
        to: &str,
        area: Option<Area>,
    ) -> Result<Proj, ProjCreateError> {
        let ctx_ptr = self.as_ptr();
        let from_c = CString::new(from).map_err(ProjCreateError::ArgumentNulError)?;
        let to_c = CString::new(to).map_err(ProjCreateError::ArgumentNulError)?;
        let proj_area = ProjArea::new(area);
        let ptr = result_from_create(ctx_ptr, unsafe {
            proj_create_crs_to_crs(ctx_ptr, from_c.as_ptr(), to_c.as_ptr(), proj_area.as_ptr())
        })
        .map_err(|e| ProjCreateError::ProjError(e.message(ctx_ptr)))?;
        // Normalise input and output order to Lon, Lat / Easting Northing by inserting
        // An axis swap operation if necessary
        let normalised = unsafe {
            let normalised = proj_normalize_for_visualization(ctx_ptr, ptr);
            // deallocate stale PJ pointer
            proj_destroy(ptr);
            normalised
        };
        Ok(Proj {
            c_proj: normalised,
            ctx: self,
        })
    }

    /// Build a transformation object that is a pipeline between two existing `Proj` objects (used
    /// by `Proj::create_crs_to_crs_from_pj` and `ProjBuilder::proj_create_crs_to_crs_from_pj`).
    fn crs_to_crs_from_pj(
        self,
        source_crs: &Proj,
        target_crs: &Proj,
        area: Option<Area>,
        options: Option<Vec<&str>>,
    ) -> Result<Proj, ProjCreateError> {
        let ctx_ptr = self.as_ptr();
        let proj_area = ProjArea::new(area);

        let mut proj_options = CStringArray::new();
        if let Some(options) = options {
            for option in options {
                proj_options
                    .push(option)
                    .map_err(ProjCreateError::ArgumentNulError)?;
            }
        }

        let ptr = result_from_create(ctx_ptr, unsafe {
            proj_create_crs_to_crs_from_pj(
                ctx_ptr,
                source_crs.c_proj,
                target_crs.c_proj,
                proj_area.as_ptr(),
                proj_options.as_ptr(),
            )
        })
        .map_err(|e| ProjCreateError::ProjError(e.message(ctx_ptr)))?;

        Ok(Proj {
            c_proj: ptr,
            ctx: self,
        })
    }
}

macro_rules! define_info_methods {
    () => {
        /// Return information about the current instance of the PROJ libary.
        ///
        /// See: <https://proj.org/development/reference/datatypes.html#c.PJ_INFO>
        ///
        /// If instead you are looking for information about the current projection / conversion, see
        /// [`Proj::proj_info`].
        ///
        /// # Safety
        /// This method contains unsafe code.
        pub fn lib_info(&self) -> Result<Info, ProjError> {
            unsafe {
                let pinfo: PJ_INFO = proj_info();
                Ok(Info {
                    major: pinfo.major,
                    minor: pinfo.minor,
                    patch: pinfo.patch,
                    release: _string(pinfo.release)?,
                    version: _string(pinfo.version)?,
                    searchpath: _string(pinfo.searchpath)?,
                })
            }
        }

        /// Check whether network access for [resource file download](https://proj.org/resource_files.html#where-are-proj-resource-files-looked-for) is currently enabled or disabled.
        ///
        /// # Safety
        /// This method contains unsafe code.
        pub fn network_enabled(&self) -> bool {
            let res = unsafe { proj_context_is_network_enabled(self.ctx()) };
            matches!(res, 1)
        }

        /// Get the URL endpoint to query for remote grids
        ///
        /// # Safety
        /// This method contains unsafe code.
        pub fn get_url_endpoint(&self) -> Result<String, ProjError> {
            Ok(unsafe { _string(proj_context_get_url_endpoint(self.ctx()))? })
        }
    };
}

impl ProjBuilder {
    define_info_methods!();

    fn ctx(&self) -> *mut PJ_CONTEXT {
        self.ctx.as_ptr()
    }

    /// Enable or disable network access for [resource file download](https://proj.org/resource_files.html#where-are-proj-resource-files-looked-for).
    ///
    /// # Safety
    /// This method contains unsafe code.
    #[cfg_attr(docsrs, doc(cfg(feature = "network")))]
    #[cfg(feature = "network")]
    pub fn enable_network(&mut self, enable: bool) -> Result<u8, ProjError> {
        if enable {
            let _ = match crate::network::set_network_callbacks(self.ctx()) {
                1 => Ok(1),
                _ => Err(ProjError::Network),
            }?;
        }
        let enable = if enable { 1 } else { 0 };
        match (enable, unsafe {
            proj_context_set_enable_network(self.ctx(), enable)
        }) {
            // we asked to switch on: switched on
            (1, 1) => Ok(1),
            // we asked to switch off: switched off
            (0, 0) => Ok(0),
            // we asked to switch off, but it's still on
            (0, 1) => Err(ProjError::Network),
            // we asked to switch on, but it's still off
            (1, 0) => Err(ProjError::Network),
            // scrëm
            _ => Err(ProjError::Network),
        }
    }

    /// Add a [resource file search path](https://proj.org/resource_files.html), maintaining existing entries.
    ///
    /// # Safety
    /// This method contains unsafe code.
    pub fn set_search_paths<P: AsRef<Path>>(&mut self, newpath: P) -> Result<(), ProjError> {
        let existing = self.lib_info()?.searchpath;
        let pathsep = if cfg!(windows) { ";" } else { ":" };
        let mut individual: Vec<&str> = existing.split(pathsep).collect();
        let np = Path::new(newpath.as_ref());
        individual.push(np.to_str().ok_or(ProjError::Path)?);
        let newlength = individual.len() as i32;
        // convert path entries to CString
        let paths_c = individual
            .iter()
            .map(|str| CString::new(*str))
            .collect::<Result<Vec<_>, std::ffi::NulError>>()?;
        // …then to raw pointers
        let paths_p: Vec<_> = paths_c.iter().map(|cstr| cstr.as_ptr()).collect();
        // …then pass the slice of raw pointers as a raw pointer (const char* const*)
        unsafe { proj_context_set_search_paths(self.ctx(), newlength, paths_p.as_ptr()) }
        Ok(())
    }

    /// Enable or disable the local cache of grid chunks
    ///
    /// To avoid repeated network access, a local cache of downloaded chunks of grids is
    /// implemented as SQLite3 database, cache.db, stored in the PROJ user writable directory.
    /// This local caching is **enabled** by default.
    /// The default maximum size of the cache is 300 MB, which is more than half of the total size
    /// of grids available, at time of writing.
    ///
    /// # Safety
    /// This method contains unsafe code.
    pub fn grid_cache_enable(&mut self, enable: bool) {
        let enable = if enable { 1 } else { 0 };
        unsafe { proj_grid_cache_set_enable(self.ctx(), enable) };
    }

    /// Set the URL endpoint to query for remote grids
    ///
    /// # Safety
    /// This method contains unsafe code.
    pub fn set_url_endpoint(&mut self, endpoint: &str) -> Result<(), ProjError> {
        let s = CString::new(endpoint)?;
        unsafe { proj_context_set_url_endpoint(self.ctx(), s.as_ptr()) };
        Ok(())
    }
}

enum Transformation {
    Projection,
    Conversion,
}

/// [Information](https://proj.org/development/reference/datatypes.html#c.PJ_INFO) about PROJ
#[derive(Clone, Debug)]
pub struct Info {
    pub major: i32,
    pub minor: i32,
    pub patch: i32,
    pub release: String,
    pub version: String,
    pub searchpath: String,
}

/// A `PROJ` Context instance, used to create a transformation object.
///
/// Create a transformation object by calling [`ProjBuilder::proj()`], [`ProjBuilder::proj_known_crs()`], [`ProjBuilder::proj_create_crs_to_crs_from_pj()`].
pub struct ProjBuilder {
    ctx: Context,
}

impl ProjBuilder {
    /// Create a new `ProjBuilder`, allowing grid downloads and other customisation.
    pub fn new() -> Self {
        ProjBuilder {
            ctx: Context::new(),
        }
    }

    /// Try to create a coordinate transformation object
    ///
    /// **Note:** for projection operations, `definition` specifies
    /// the **output** projection; input coordinates
    /// are assumed to be geodetic in radians, unless an inverse projection is intended.
    ///
    /// For conversion operations, `definition` defines input, output, and
    /// any intermediate steps that are required. See the `convert` example for more details.
    ///
    /// # Safety
    /// This method contains unsafe code.
    pub fn proj(self, definition: &str) -> Result<Proj, ProjCreateError> {
        ProjContext::Owned(self.ctx).transform_string(definition)
    }

    /// Try to create a transformation object that is a pipeline between two known coordinate reference systems.
    /// `from` and `to` can be:
    ///
    /// - an `"AUTHORITY:CODE"`, like `"EPSG:25832"`.
    /// - a PROJ string, like `"+proj=longlat +datum=WGS84"`. When using that syntax, the unit is expected to be degrees.
    /// - the name of a CRS as found in the PROJ database, e.g `"WGS84"`, `"NAD27"`, etc.
    /// - more generally, any string accepted by [`new()`](struct.Proj.html#method.new)
    ///
    /// To limit the choice of coordinate operations to an area of use, pass it as `area`.
    ///
    /// ## A Note on Coordinate Order
    /// The required input **and** output coordinate order is **normalised** to `Longitude, Latitude` / `Easting, Northing`.
    ///
    /// This overrides the expected order of the specified input and / or output CRS if necessary.
    /// See the [PROJ API](https://proj.org/development/reference/functions.html#c.proj_normalize_for_visualization)
    ///
    /// For example: per its definition, EPSG:4326 has an axis order of Latitude, Longitude. Without
    /// normalisation, crate users would have to
    /// [remember](https://proj.org/development/reference/functions.html#c.proj_create_crs_to_crs)
    /// to reverse the coordinates of `Point` or `Coordinate` structs in order for a conversion operation to
    /// return correct results.
    ///
    ///```rust
    /// # use approx::assert_relative_eq;
    /// use proj::{Proj, Coord};
    ///
    /// let from = "EPSG:2230";
    /// let to = "EPSG:26946";
    /// let nad_ft_to_m = Proj::new_known_crs(&from, &to, None).unwrap();
    /// let result = nad_ft_to_m
    ///     .convert((4760096.421921f64, 3744293.729449f64))
    ///     .unwrap();
    /// assert_relative_eq!(result.x(), 1450880.29, epsilon = 1.0e-2);
    /// assert_relative_eq!(result.y(), 1141263.01, epsilon = 1.0e-2);
    /// ```
    ///
    /// # Safety
    /// This method contains unsafe code.
    pub fn proj_known_crs(
        self,
        from: &str,
        to: &str,
        area: Option<Area>,
    ) -> Result<Proj, ProjCreateError> {
        ProjContext::Owned(self.ctx).transform_epsg(from, to, area)
    }
    /// Builder version of [`create_crs_to_crs_from_pj()`](fn@Proj::create_crs_to_crs_from_pj())
    pub fn proj_create_crs_to_crs_from_pj(
        self,
        source_crs: &Proj,
        target_crs: &Proj,
        area: Option<Area>,
        options: Option<Vec<&str>>,
    ) -> Result<Proj, ProjCreateError> {
        ProjContext::Owned(self.ctx).crs_to_crs_from_pj(source_crs, target_crs, area, options)
    }
}

impl Default for ProjBuilder {
    fn default() -> Self {
        Self::new()
    }
}

/// A coordinate transformation object.
///
/// A `Proj` can be constructed a few different ways:
///
/// * [`ProjBuilder`]
/// * [`Proj::new`]
/// * [`Proj::new_known_crs`]
///
/// # Examples
///
/// ```rust
/// # use approx::assert_relative_eq;
/// use proj::{Proj, Coord};
///
/// let from = "EPSG:2230";
/// let to = "EPSG:26946";
/// let nad_ft_to_m = Proj::new_known_crs(&from, &to, None).unwrap();
/// let result = nad_ft_to_m
///     .convert((4760096.421921f64, 3744293.729449f64))
///     .unwrap();
/// assert_relative_eq!(result.x(), 1450880.29, epsilon=1.0e-2);
/// assert_relative_eq!(result.y(), 1141263.01, epsilon=1.0e-2);
/// ```
pub struct Proj {
    c_proj: *mut PJconsts,
    ctx: ProjContext,
}

// `Proj` is intentionally neither `Send` nor `Sync` (enforced by its raw pointers and the `Rc`
// inside `ProjContext`). A PROJ context must not be used concurrently from more than one thread,
// and the shared per-thread context is reference counted with a non-atomic `Rc`. Do not add
// `unsafe impl Send`/`Sync`: create a separate `Proj` per thread instead (as pyproj does).

impl Proj {
    /// Create a coordinate metadata object to be used in coordinate operations.
    ///
    /// This creates a coordinate metadata object that can be used in coordinate operations,
    /// such as transformations. The coordinate metadata object contains information
    /// about the coordinates, such as the epoch they are referenced to.
    ///
    /// # Note
    /// Only **transformation objects** (e.g. those created by calling [`new()`](fn@Proj::new())) can be
    /// converted to metadata objects. They cannot be created from pipelines.
    ///
    /// # Arguments
    ///
    /// * `epoch` - The epoch that the coordinates are referenced to.
    ///
    /// # Returns
    ///
    /// A new coordinate metadata object or an error if creation failed.
    ///
    /// # Safety
    /// This method contains unsafe code.
    pub fn coordinate_metadata_create(&self, epoch: f64) -> Result<Proj, ProjCreateError> {
        // Clone the context so the metadata object owns a distinct one rather than continuing to
        // share the source's context.
        let ctx = self.ctx.clone_owned();
        let ctx_ptr = ctx.as_ptr();

        let ptr = result_from_create(ctx_ptr, unsafe {
            proj_coordinate_metadata_create(ctx_ptr, self.c_proj, epoch)
        })
        .map_err(|_| ProjCreateError::MetadataObjectCreation)?;

        Ok(Proj { c_proj: ptr, ctx })
    }

    /// Get the epoch from a coordinate metadata object.
    ///
    /// This retrieves the epoch associated with a coordinate metadata object.
    ///
    /// # Returns
    ///
    /// The epoch value as a float, or [`f64::NAN`] if the object doesn't have an associated epoch.
    ///
    /// # Safety
    /// This method contains unsafe code.
    pub fn coordinate_metadata_get_epoch(&self) -> f64 {
        unsafe { proj_coordinate_metadata_get_epoch(self.ctx(), self.c_proj) }
    }

    /// Try to create a new transformation object
    ///
    /// **Note:** for projection operations, `definition` specifies
    /// the **output** projection; input coordinates
    /// are assumed to be geodetic in radians, unless an inverse projection is intended.
    ///
    /// For conversion operations, `definition` defines input, output, and
    /// any intermediate steps that are required. See the `convert` example for more details.
    ///
    /// # Examples
    ///
    /// Constructing a `Proj` from a PROJ string definition:
    ///
    /// ```
    /// let transformer = proj::Proj::new(
    ///     "+proj=merc +lat_ts=56.5 +ellps=GRS80"
    /// ).unwrap();
    /// ```
    ///
    /// A `TryFrom` implementation is available which wraps `new`:
    ///
    /// ```
    /// use std::convert::TryFrom;
    ///
    /// let transformer = proj::Proj::try_from(
    ///     "+proj=merc +lat_ts=56.5 +ellps=GRS80"
    /// ).unwrap();
    /// ```
    ///
    /// # Safety
    ///
    /// This method contains unsafe code.
    // In contrast to proj v4.x, the type of transformation
    // is signalled by the choice of enum used as input to the PJ_COORD union
    // PJ_LP signals projection of geodetic coordinates, with output being PJ_XY
    // and vice versa, or using PJ_XY for conversion operations
    pub fn new(definition: &str) -> Result<Proj, ProjCreateError> {
        thread_local_context().transform_string(definition)
    }

    /// Try to create a new transformation object that is a pipeline between two known coordinate reference systems.
    /// `from` and `to` can be:
    ///
    /// - an `"AUTHORITY:CODE"`, like `"EPSG:25832"`.
    /// - a PROJ string, like `"+proj=longlat +datum=WGS84"`. When using that syntax, the unit is expected to be degrees.
    /// - the name of a CRS as found in the PROJ database, e.g `"WGS84"`, `"NAD27"`, etc.
    /// - more generally, any string accepted by [`new()`](struct.Proj.html#method.new)
    ///
    /// To limit the choice of coordinate operations to an area of use, pass it as `area`.
    ///
    /// ## A Note on Coordinate Order
    /// The required input **and** output coordinate order is **normalised** to `Longitude, Latitude` / `Easting, Northing`.
    ///
    /// This overrides the expected order of the specified input and / or output CRS if necessary.
    /// See the [PROJ API](https://proj.org/development/reference/functions.html#c.proj_normalize_for_visualization)
    ///
    /// For example: per its definition, EPSG:4326 has an axis order of Latitude, Longitude. Without
    /// normalisation, crate users would have to
    /// [remember](https://proj.org/development/reference/functions.html#c.proj_create_crs_to_crs)
    /// to reverse the coordinates of `Point` or `Coordinate` structs in order for a conversion operation to
    /// return correct results.
    //
    /// # Examples
    ///
    /// Constructing a `Proj` from a source CRS and target CRS:
    ///
    /// ```rust
    /// let transformer = proj::Proj::new_known_crs(
    ///     "EPSG:2230",
    ///     "EPSG:26946",
    ///     None
    /// ).unwrap();
    /// ```
    ///
    /// A `TryFrom` implementation is available which wraps `new_known_crs`:
    ///
    /// ```rust
    /// use std::convert::TryFrom;
    ///
    /// let transformer = proj::Proj::try_from((
    ///     "EPSG:2230",
    ///     "EPSG:26946"
    /// )).unwrap();
    /// ```
    ///
    /// # Safety
    ///
    /// This method contains unsafe code.
    pub fn new_known_crs(
        from: &str,
        to: &str,
        area: Option<Area>,
    ) -> Result<Proj, ProjCreateError> {
        thread_local_context().transform_epsg(from, to, area)
    }

    /// Return the authority identifiers of the object, for example `EPSG:3035`.
    ///
    /// The result is empty if the object has no identifier. This is the case for a CRS created
    /// from a PROJ string, a custom CRS, and most ESRI WKT.
    ///
    /// ```rust
    /// use proj::Proj;
    ///
    /// let crs = Proj::new("EPSG:3035").unwrap();
    /// let ids = crs.identifiers().unwrap();
    /// assert_eq!(ids[0].auth_name, "EPSG");
    /// assert_eq!(ids[0].code, "3035");
    /// assert_eq!(ids[0].to_string(), "EPSG:3035");
    /// ```
    pub fn identifiers(&self) -> Result<Vec<Identifier>, ProjError> {
        let mut identifiers = Vec::new();
        for index in 0.. {
            // PROJ returns null when the index is out of range or the object has no identifiers.
            let auth_name = unsafe { proj_get_id_auth_name(self.c_proj, index) };
            let code = unsafe { proj_get_id_code(self.c_proj, index) };
            if auth_name.is_null() || code.is_null() {
                break;
            }
            identifiers.push(Identifier {
                auth_name: unsafe { _string(auth_name)? },
                code: unsafe { _string(code)? },
            });
        }
        Ok(identifiers)
    }

    /// Find known CRSs that match this CRS.
    ///
    /// Use this method when [`Proj::identifiers`] returns no identifier, for example for a CRS
    /// created from a PROJ string or ESRI WKT. PROJ compares the CRS with the CRSs in its
    /// database. Each result is a candidate CRS and a confidence value from 0 to 100, in order of
    /// decreasing confidence. The result is empty if PROJ finds no match.
    ///
    /// `auth_name` limits the search to one authority, for example `Some("EPSG")`. If it is
    /// `None`, PROJ searches all authorities.
    ///
    /// Each candidate has its own context, cloned from the context of `self`.
    ///
    /// See <https://proj.org/en/stable/development/reference/functions.html#c.proj_identify>
    ///
    /// ```rust
    /// use proj::Proj;
    ///
    /// let crs = Proj::new("+proj=utm +zone=31 +datum=WGS84 +type=crs").unwrap();
    /// assert!(crs.identifiers().unwrap().is_empty());
    ///
    /// let candidates = crs.identify(Some("EPSG")).unwrap();
    /// let (best, confidence) = &candidates[0];
    /// assert_eq!(best.identifiers().unwrap()[0].to_string(), "EPSG:32631");
    /// assert!(*confidence >= 70);
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`ProjError::Identify`] if PROJ cannot identify the object, for example because
    /// it is not a CRS.
    pub fn identify(&self, auth_name: Option<&str>) -> Result<Vec<(Proj, i32)>, ProjError> {
        let auth_name = auth_name.map(CString::new).transpose()?;
        let auth_name_ptr = auth_name.as_ref().map_or(ptr::null(), |name| name.as_ptr());
        let mut confidence = ptr::null_mut();
        let list = unsafe {
            proj_identify(
                self.ctx(),
                self.c_proj,
                auth_name_ptr,
                ptr::null(),
                &mut confidence,
            )
        };
        let result = IdentifyResult { list, confidence };
        if result.list.is_null() {
            return Err(ProjError::Identify);
        }
        let count = unsafe { proj_list_get_count(result.list) };
        if count > 0 && result.confidence.is_null() {
            return Err(ProjError::Identify);
        }
        let mut candidates = Vec::with_capacity(count.max(0) as usize);
        for index in 0..count {
            let ctx = self.ctx.clone_owned();
            let ctx_ptr = ctx.as_ptr();
            let c_proj = unsafe { proj_list_get(ctx_ptr, result.list, index) };
            if c_proj.is_null() {
                return Err(ProjError::Identify);
            }
            let candidate = Proj { c_proj, ctx };
            let confidence = unsafe { *result.confidence.add(index as usize) };
            candidates.push((candidate, confidence));
        }
        Ok(candidates)
    }

    /// Create a transformation object that is a pipeline _between_ two known coordinate reference systems.
    ///
    /// This is similar to using [`Proj::new_known_crs()`] except that it accepts existing [`Proj`] objects
    /// instead of string identifiers.
    ///
    /// # Note on Coordinate Metadata
    /// Starting with PROJ 9.4, both source **and** target can be `CoordinateMetadata` objects, allowing for
    /// changes of coordinate epochs (though in practice this is limited to use of velocity grids
    /// inside the same dynamic CRS). In the `proj` crate, `CoordinateMetadata` is
    /// a [`Proj`] struct created with [`Proj::coordinate_metadata_create()`].
    ///
    /// # Arguments
    ///
    /// * `target_crs` - The target CRS or coordinate metadata object
    /// * `area` - Optional area of use to help select the appropriate transformation
    /// * `options` - Optional list of strings with "KEY=VALUE" format. Supported options include:
    ///   * `AUTHORITY=name`: to restrict the authority of coordinate operations looked up in the database.
    ///   * `ACCURACY=value`: to set the minimum desired accuracy (in metres) of the candidate coordinate operations.
    ///   * `ALLOW_BALLPARK=YES/NO`: can be set to NO to disallow the use of Ballpark transformation.
    ///   * `ONLY_BEST=YES/NO`: Can be set to YES to cause PROJ to error out if the best transformation cannot be used.
    ///   * `FORCE_OVER=YES/NO`: can be set to YES to force the +over flag on the transformation.
    ///
    /// # Returns
    ///
    /// A new transformation object or an error if creation failed
    ///
    /// # Examples
    ///
    /// Constructing a `Proj` from a source CRS and target CRS:
    ///
    /// ```rust
    /// // UTM Zone 6 US Survey Feet to Metres
    /// # use approx::assert_relative_eq;
    /// let from = proj::Proj::new("EPSG:2230").unwrap();
    /// let to = proj::Proj::new("EPSG:26946").unwrap();
    /// let transformer = from.create_crs_to_crs_from_pj(&to, None, None).unwrap();
    /// let result = transformer
    ///     .convert((4760096.421921, 3744293.729449))
    ///     .unwrap();
    /// assert_relative_eq!(result.0, 1450880.2910605022, epsilon = 1.0e-8);
    /// assert_relative_eq!(result.1, 1141263.0111604782, epsilon = 1.0e-8);
    /// ```
    /// # Safety
    /// This method contains unsafe code.
    pub fn create_crs_to_crs_from_pj(
        &self,
        target_crs: &Proj,
        area: Option<Area>,
        options: Option<Vec<&str>>,
    ) -> Result<Proj, ProjCreateError> {
        // Clone the context so the new object owns a distinct one rather than continuing to share
        // the source's context.
        self.ctx
            .clone_owned()
            .crs_to_crs_from_pj(self, target_crs, area, options)
    }

    /// This method has no effect.
    ///
    /// PROJ reads the area of use only when it creates a transformation object, to choose the
    /// candidate coordinate operations. A change to the area after creation does not change
    /// the operations. To limit the operations to an area of use, pass it as `area` to
    /// [`Proj::new_known_crs`], [`Proj::create_crs_to_crs_from_pj`], or the equivalent
    /// [`ProjBuilder`] methods.
    #[deprecated(
        since = "0.32.0",
        note = "this method has no effect: pass the area of use when you create the `Proj`"
    )]
    pub fn area_set_bbox(&mut self, _new_bbox: Area) {}

    define_info_methods!();

    fn ctx(&self) -> *mut PJ_CONTEXT {
        self.ctx.as_ptr()
    }

    /// Returns the area of use of a projection
    ///
    /// When multiple usages are available, the first one will be returned.
    /// The bounding box coordinates are in degrees.
    ///
    /// According to upstream, both the area of use and the projection name
    /// might have not been defined, so they are optional.
    pub fn area_of_use(&self) -> Result<(Option<Area>, Option<String>), ProjError> {
        let mut out_west_lon_degree = MaybeUninit::uninit();
        let mut out_south_lat_degree = MaybeUninit::uninit();
        let mut out_east_lon_degree = MaybeUninit::uninit();
        let mut out_north_lat_degree = MaybeUninit::uninit();
        let mut out_area_name = MaybeUninit::uninit();
        let res = unsafe {
            proj_get_area_of_use(
                self.ctx(),
                self.c_proj,
                out_west_lon_degree.as_mut_ptr(),
                out_south_lat_degree.as_mut_ptr(),
                out_east_lon_degree.as_mut_ptr(),
                out_north_lat_degree.as_mut_ptr(),
                out_area_name.as_mut_ptr(),
            )
        };
        if res == 0 {
            Err(ProjError::UnknownAreaOfUse)
        } else {
            let west = unsafe { out_west_lon_degree.assume_init() };
            let south = unsafe { out_south_lat_degree.assume_init() };
            let east = unsafe { out_east_lon_degree.assume_init() };
            let north = unsafe { out_north_lat_degree.assume_init() };
            let name = unsafe {
                let name = out_area_name.assume_init();
                if !name.is_null() {
                    Some(_string(name)?)
                } else {
                    None
                }
            };

            // comparing against float point sentinel values is a reasonable usage of exact
            // floating point comparison
            #[allow(clippy::float_cmp)]
            let area = if west != -1000.0 && south != -1000.0 && east != -1000.0 && north != -1000.0
            {
                Some(Area {
                    west,
                    south,
                    east,
                    north,
                })
            } else {
                None
            };
            Ok((area, name))
        }
    }

    /// Get information about a specific transformation object.
    ///
    /// See <https://proj.org/development/reference/functions.html#c.proj_pj_info>
    ///
    /// If instead you are looking for information about the PROJ installation, see
    /// [`Proj::lib_info`].
    ///
    /// # Safety
    /// This method contains unsafe code.
    pub fn proj_info(&self) -> ProjInfo {
        unsafe {
            let pj_info = proj_pj_info(self.c_proj);
            let id = if pj_info.id.is_null() {
                None
            } else {
                Some(_string(pj_info.id).expect("PROJ built an invalid string"))
            };
            let description = if pj_info.description.is_null() {
                None
            } else {
                Some(_string(pj_info.description).expect("PROJ built an invalid string"))
            };
            let definition = if pj_info.definition.is_null() {
                None
            } else {
                Some(_string(pj_info.definition).expect("PROJ built an invalid string"))
            };
            let has_inverse = pj_info.has_inverse == 1;
            ProjInfo {
                id,
                description,
                definition,
                has_inverse,
                accuracy: pj_info.accuracy,
            }
        }
    }

    /// Get the current definition from `PROJ`
    ///
    /// # Safety
    /// This method contains unsafe code.
    pub fn def(&self) -> Result<String, ProjError> {
        self.proj_info().definition.ok_or(ProjError::Definition)
    }

    /// Project geodetic coordinates (in radians) into the projection specified by `definition`
    ///
    /// **Note:** specifying `inverse` as `true` carries out an inverse projection *to* geodetic coordinates
    /// (in radians) from the projection specified by `definition`.
    ///
    /// # Safety
    /// This method contains unsafe code.
    pub fn project<C, F>(&self, point: C, inverse: bool) -> Result<C, ProjError>
    where
        C: Coord<F>,
        F: CoordinateType,
    {
        let inv = if inverse {
            PJ_DIRECTION_PJ_INV
        } else {
            PJ_DIRECTION_PJ_FWD
        };
        let c_x: c_double = point.x().to_f64().ok_or(ProjError::FloatConversion)?;
        let c_y: c_double = point.y().to_f64().ok_or(ProjError::FloatConversion)?;
        let c_z: c_double = point.z().to_f64().ok_or(ProjError::FloatConversion)?;
        let c_t: c_double = point.t().to_f64().ok_or(ProjError::FloatConversion)?;
        let new_x;
        let new_y;
        let new_z;
        let new_t;
        let err;
        // Input coords are defined in terms of lambda & phi, using the PJ_LP struct.
        // This signals that we wish to project geodetic coordinates.
        // For conversion (i.e. between projected coordinates) you should use
        // PJ_XY {x: , y: }
        let coords = PJ_LPZT {
            lam: c_x,
            phi: c_y,
            z: c_z,
            t: c_t,
        };
        unsafe {
            proj_errno_reset(self.c_proj);
            // PJ_DIRECTION_* determines a forward or inverse projection
            let trans = proj_trans(self.c_proj, inv, PJ_COORD { lpzt: coords });
            // output of coordinates uses the PJ_XY struct
            new_x = trans.xyz.x;
            new_y = trans.xyz.y;
            new_z = trans.xyz.z;
            new_t = trans.xyzt.t;
            err = proj_errno(self.c_proj);
        }
        if err == 0 {
            Ok(Coord::from_xyzt(
                F::from(new_x).ok_or(ProjError::FloatConversion)?,
                F::from(new_y).ok_or(ProjError::FloatConversion)?,
                F::from(new_z).ok_or(ProjError::FloatConversion)?,
                F::from(new_t).ok_or(ProjError::FloatConversion)?,
            ))
        } else {
            Err(ProjError::Projection(error_message(err)?))
        }
    }

    /// Convert projected coordinates between coordinate reference systems.
    ///
    /// Input and output CRS may be specified in two ways:
    /// 1. Using the PROJ `pipeline` operator. This method makes use of the [`pipeline`](http://proj4.org/operations/pipeline.html)
    ///    functionality available since `PROJ` 5.
    ///    This has the advantage of being able to chain an arbitrary combination of projection, conversion,
    ///    and transformation steps, allowing for extremely complex operations ([`new`](#method.new))
    /// 2. Using EPSG codes or `PROJ` strings to define input and output CRS ([`new_known_crs`](#method.new_known_crs))
    ///
    /// ## A Note on Coordinate Order
    /// Depending on the method used to instantiate the `Proj` object, coordinate input and output order may vary:
    /// - If you have used [`new`](#method.new), it is assumed that you've specified the order using the input string,
    ///   or that you are aware of the required input order and expected output order.
    /// - If you have used [`new_known_crs`](#method.new_known_crs), input and output order are **normalised**
    ///   to Longitude, Latitude / Easting, Northing.
    ///
    /// The following example converts from NAD83 US Survey Feet (EPSG 2230) to NAD83 Metres (EPSG 26946)
    ///
    /// ```rust
    /// # use approx::assert_relative_eq;
    /// use proj::{Proj, Coord};
    ///
    /// let from = "EPSG:2230";
    /// let to = "EPSG:26946";
    /// let ft_to_m = Proj::new_known_crs(&from, &to, None).unwrap();
    /// let result = ft_to_m
    ///     .convert((4760096.421921, 3744293.729449))
    ///     .unwrap();
    /// assert_relative_eq!(result.x() as f64, 1450880.29, epsilon=1e-2);
    /// assert_relative_eq!(result.y() as f64, 1141263.01, epsilon=1e-2);
    /// ```
    ///
    /// # Safety
    /// This method contains unsafe code.
    pub fn convert<C, F>(&self, point: C) -> Result<C, ProjError>
    where
        C: Coord<F>,
        F: CoordinateType,
    {
        let c_x: c_double = point.x().to_f64().ok_or(ProjError::FloatConversion)?;
        let c_y: c_double = point.y().to_f64().ok_or(ProjError::FloatConversion)?;
        let c_z: c_double = point.z().to_f64().ok_or(ProjError::FloatConversion)?;
        let c_t: c_double = point.t().to_f64().ok_or(ProjError::FloatConversion)?;
        let new_x;
        let new_y;
        let new_z;
        let new_t;
        let err;

        // This doesn't seem strictly correct, but if we set PJ_XY or PJ_LP here, the
        // other two values remain uninitialized and we can't be sure that libproj
        // doesn't try to read them. proj_trans_generic does the same thing.
        let xyzt = PJ_XYZT {
            x: c_x,
            y: c_y,
            z: c_z,
            t: c_t,
        };
        unsafe {
            proj_errno_reset(self.c_proj);
            let trans = proj_trans(self.c_proj, PJ_DIRECTION_PJ_FWD, PJ_COORD { xyzt });
            new_x = trans.xyz.x;
            new_y = trans.xyz.y;
            new_z = trans.xyz.z;
            new_t = trans.xyzt.t;
            err = proj_errno(self.c_proj);
        }
        if err == 0 {
            Ok(C::from_xyzt(
                F::from(new_x).ok_or(ProjError::FloatConversion)?,
                F::from(new_y).ok_or(ProjError::FloatConversion)?,
                F::from(new_z).ok_or(ProjError::FloatConversion)?,
                F::from(new_t).ok_or(ProjError::FloatConversion)?,
            ))
        } else {
            Err(ProjError::Conversion(error_message(err)?))
        }
    }

    /// Convert a mutable slice (or anything that can deref into a mutable slice) of `Coord`s
    ///
    /// The following example converts from NAD83 US Survey Feet (EPSG 2230) to NAD83 Metres (EPSG 26946)
    ///
    /// ## A Note on Coordinate Order
    /// Depending on the method used to instantiate the `Proj` object, coordinate input and output order may vary:
    /// - If you have used [`new`](#method.new), it is assumed that you've specified the order using the input string,
    ///   or that you are aware of the required input order and expected output order.
    /// - If you have used [`new_known_crs`](#method.new_known_crs), input and output order are **normalised**
    ///   to Longitude, Latitude / Easting, Northing.
    ///
    /// ```rust
    /// use proj::{Proj, Coord};
    ///
    /// # use approx::assert_relative_eq;
    /// // Convert from NAD83(NSRS2007) to NAD83(2011)
    /// let from = "EPSG:4759";
    /// let to = "EPSG:4317";
    /// let NAD83_old_to_new = Proj::new_known_crs(&from, &to, None).unwrap();
    /// let mut v = vec![
    ///     (-98.5421515000, 39.2240867222),
    ///     (-98.3166503906, 38.7112325390),
    /// ];
    /// NAD83_old_to_new.convert_array(&mut v);
    /// assert_relative_eq!(v[0].x(), -98.54, epsilon=1e-2);
    /// assert_relative_eq!(v[1].y(), 38.71, epsilon=1e-2);
    /// ```
    ///
    /// # Safety
    /// This method contains unsafe code.
    // TODO: there may be a way of avoiding some allocations, but transmute won't work because
    // PJ_COORD and Coord<T> are different sizes
    pub fn convert_array<'a, C, F>(&self, points: &'a mut [C]) -> Result<&'a mut [C], ProjError>
    where
        C: Coord<F>,
        F: CoordinateType,
    {
        self.array_general(points, Transformation::Conversion, false)
    }

    /// Project an array of geodetic coordinates (in radians) into the projection specified by `definition`
    ///
    /// **Note:** specifying `inverse` as `true` carries out an inverse projection *to* geodetic coordinates
    /// (in radians) from the projection specified by `definition`.
    ///
    /// ```rust
    /// use proj::{Proj, Coord};
    ///
    /// # use approx::assert_relative_eq;
    /// let from = "EPSG:2230";
    /// let to = "EPSG:26946";
    /// let ft_to_m = Proj::new_known_crs(&from, &to, None).unwrap();
    /// let mut v = vec![
    ///     (4760096.421921, 3744293.729449),
    ///     (4760197.421921, 3744394.729449),
    /// ];
    /// ft_to_m.convert_array(&mut v).unwrap();
    /// assert_relative_eq!(v[0].x(), 1450880.29, epsilon=1e-2);
    /// assert_relative_eq!(v[1].y(), 1141293.79, epsilon=1e-2);
    /// ```
    ///
    /// # Safety
    /// This method contains unsafe code.
    // TODO: there may be a way of avoiding some allocations, but transmute won't work because
    // PJ_COORD and Coord<T> are different sizes
    pub fn project_array<'a, C, F>(
        &self,
        points: &'a mut [C],
        inverse: bool,
    ) -> Result<&'a mut [C], ProjError>
    where
        C: Coord<F>,
        F: CoordinateType,
    {
        self.array_general(points, Transformation::Projection, inverse)
    }

    /// Transform boundary densifying the edges to account for nonlinear transformations along
    /// these edges and extracting the outermost bounds.
    ///
    /// Input and output CRS may be specified in two ways:
    /// 1. Using the PROJ `pipeline` operator. This method makes use of the [`pipeline`](http://proj4.org/operations/pipeline.html)
    ///    functionality available since `PROJ` 5.
    ///    This has the advantage of being able to chain an arbitrary combination of projection, conversion,
    ///    and transformation steps, allowing for extremely complex operations ([`new`](#method.new))
    /// 2. Using EPSG codes or `PROJ` strings to define input and output CRS ([`new_known_crs`](#method.new_known_crs))
    ///
    /// The `densify_pts` parameter describes the number of points to add to each edge to account
    /// for nonlinear edges produced by the transform process. Large numbers will produce worse
    /// performance.
    ///
    /// The following example converts from NAD83 US Survey Feet (EPSG 2230) to NAD83 Metres (EPSG 26946)
    ///
    /// ```rust
    /// # use approx::assert_relative_eq;
    /// use proj::{Proj, Coord};
    ///
    /// let from = "EPSG:2230";
    /// let to = "EPSG:26946";
    /// let ft_to_m = Proj::new_known_crs(&from, &to, None).unwrap();
    /// let result = ft_to_m
    ///     .transform_bounds(4760096.421921, 3744293.729449, 4760196.421921, 3744393.729449, 21)
    ///     .unwrap();
    /// assert_relative_eq!(result[0] as f64, 1450880.29, epsilon=1e-2);
    /// assert_relative_eq!(result[1] as f64, 1141263.01, epsilon=1e-2);
    /// assert_relative_eq!(result[2] as f64, 1450910.77, epsilon=1e-2);
    /// assert_relative_eq!(result[3] as f64, 1141293.49, epsilon=1e-2);
    /// ```
    ///
    /// # Safety
    /// This method contains unsafe code.
    pub fn transform_bounds<F>(
        &self,
        left: F,
        bottom: F,
        right: F,
        top: F,
        densify_pts: i32,
    ) -> Result<[F; 4], ProjError>
    where
        F: CoordinateType,
    {
        let mut new_left = f64::default();
        let mut new_bottom = f64::default();
        let mut new_right = f64::default();
        let mut new_top = f64::default();
        let err;

        unsafe {
            proj_errno_reset(self.c_proj);
            let _success = proj_trans_bounds(
                self.ctx(),
                self.c_proj,
                PJ_DIRECTION_PJ_FWD,
                left.to_f64().ok_or(ProjError::FloatConversion)?,
                bottom.to_f64().ok_or(ProjError::FloatConversion)?,
                right.to_f64().ok_or(ProjError::FloatConversion)?,
                top.to_f64().ok_or(ProjError::FloatConversion)?,
                &mut new_left,
                &mut new_bottom,
                &mut new_right,
                &mut new_top,
                densify_pts,
            );
            err = proj_errno(self.c_proj);
        }

        if err == 0 {
            Ok([
                F::from(new_left).ok_or(ProjError::FloatConversion)?,
                F::from(new_bottom).ok_or(ProjError::FloatConversion)?,
                F::from(new_right).ok_or(ProjError::FloatConversion)?,
                F::from(new_top).ok_or(ProjError::FloatConversion)?,
            ])
        } else {
            Err(ProjError::Conversion(error_message(err)?))
        }
    }

    // array conversion and projection logic is almost identical;
    // transform points in input array into PJ_COORD, transform them, error-check, then re-fill
    // input slice with points. Only the actual transformation ops vary slightly.
    fn array_general<'a, C, F>(
        &self,
        points: &'a mut [C],
        op: Transformation,
        inverse: bool,
    ) -> Result<&'a mut [C], ProjError>
    where
        C: Coord<F>,
        F: CoordinateType,
    {
        let inv = if inverse {
            PJ_DIRECTION_PJ_INV
        } else {
            PJ_DIRECTION_PJ_FWD
        };
        // we need PJ_COORD to convert
        let mut pj = points
            .iter()
            .map(|point| {
                let c_x: c_double = point.x().to_f64().ok_or(ProjError::FloatConversion)?;
                let c_y: c_double = point.y().to_f64().ok_or(ProjError::FloatConversion)?;
                let c_z: c_double = point.z().to_f64().ok_or(ProjError::FloatConversion)?;
                let c_t: c_double = point.t().to_f64().ok_or(ProjError::FloatConversion)?;
                Ok(PJ_COORD {
                    xyzt: PJ_XYZT {
                        x: c_x,
                        y: c_y,
                        z: c_z,
                        t: c_t,
                    },
                })
            })
            .collect::<Result<Vec<_>, ProjError>>()?;
        pj.shrink_to_fit();
        // explicitly create the raw pointer to ensure it lives long enough
        let mp = pj.as_mut_ptr();
        // Transformation operations are slightly different
        let (trans, err) = match op {
            Transformation::Conversion => unsafe {
                proj_errno_reset(self.c_proj);
                (
                    proj_trans_array(self.c_proj, PJ_DIRECTION_PJ_FWD, pj.len(), mp),
                    proj_errno(self.c_proj),
                )
            },
            Transformation::Projection => unsafe {
                proj_errno_reset(self.c_proj);
                (
                    proj_trans_array(self.c_proj, inv, pj.len(), mp),
                    proj_errno(self.c_proj),
                )
            },
        };
        if err == 0 && trans == 0 {
            // re-fill original slice with Coords
            // feels a bit clunky, but we're guaranteed that pj and points have the same length
            unsafe {
                for (i, coord) in pj.iter().enumerate() {
                    points[i] = Coord::from_xyzt(
                        F::from(coord.xyzt.x).ok_or(ProjError::FloatConversion)?,
                        F::from(coord.xyzt.y).ok_or(ProjError::FloatConversion)?,
                        F::from(coord.xyzt.z).ok_or(ProjError::FloatConversion)?,
                        F::from(coord.xyzt.t).ok_or(ProjError::FloatConversion)?,
                    )
                }
            }
            Ok(points)
        } else {
            Err(ProjError::Projection(error_message(err)?))
        }
    }

    /// Return the projjson representation of a transformation
    ///
    /// # Safety
    /// This method contains unsafe code.
    pub fn to_projjson(
        &self,
        multiline: Option<bool>,
        indentation_width: Option<usize>,
        schema: Option<&str>,
    ) -> Result<String, ProjError> {
        let mut proj_options = CStringArray::new();
        if let Some(multiline) = multiline {
            if multiline {
                proj_options.push("MULTILINE=YES")?;
            } else {
                proj_options.push("MULTILINE=NO")?;
            }
        }
        if let Some(indentation_width) = indentation_width {
            proj_options.push(format!("INDENTATION_WIDTH={indentation_width}"))?;
        }
        if let Some(schema) = schema {
            proj_options.push(format!("SCHEMA={schema}"))?;
        }
        unsafe {
            let out_ptr = proj_as_projjson(self.ctx(), self.c_proj, proj_options.as_ptr());
            if out_ptr.is_null() {
                Err(ProjError::ExportToJson)
            } else {
                Ok(_string(out_ptr)?)
            }
        }
    }

    pub fn as_wkt(
        &self,
        version: Option<WktVersion>,
        options: Option<WktOptions>,
    ) -> Result<String, ProjError> {
        let mut proj_options = CStringArray::new();
        if let Some(options) = options {
            if let Some(multiline) = options.multiline {
                proj_options.push(format!(
                    "MULTILINE={}",
                    if multiline { "YES" } else { "NO" }
                ))?;
            }

            if let Some(indentation_width) = options.indentation_width {
                proj_options.push(format!("INDENTATION_WIDTH={indentation_width}"))?;
            }

            if let Some(ref output_axis) = options.output_axis {
                proj_options.push(format!(
                    "OUTPUT_AXIS={}",
                    match output_axis {
                        WktOutputAxis::Auto => "AUTO",
                        WktOutputAxis::Yes => "YES",
                        WktOutputAxis::No => "NO",
                    }
                ))?;
            }

            if let Some(strict) = options.strict {
                proj_options.push(format!("STRICT={}", if strict { "YES" } else { "NO" }))?;
            }

            if let Some(allow_ellipsoidal_height_as_vertical_crs) =
                options.allow_ellipsoidal_height_as_vertical_crs
            {
                proj_options.push(format!(
                    "ALLOW_ELLIPSOIDAL_HEIGHT_AS_VERTICAL_CRS={}",
                    if allow_ellipsoidal_height_as_vertical_crs {
                        "YES"
                    } else {
                        "NO"
                    }
                ))?;
            }

            if let Some(allow_linunit_node) = options.allow_linunit_node {
                proj_options.push(format!(
                    "ALLOW_LINUNIT_NODE={}",
                    if allow_linunit_node { "YES" } else { "NO" }
                ))?;
            }
        }

        let wkt_type = match version.unwrap_or(WktVersion::Wkt2_2019) {
            WktVersion::Wkt2_2015 => PJ_WKT_TYPE_PJ_WKT2_2015,
            WktVersion::Wkt2_2015_Simplified => PJ_WKT_TYPE_PJ_WKT2_2015_SIMPLIFIED,
            WktVersion::Wkt2_2019 => PJ_WKT_TYPE_PJ_WKT2_2019,
            WktVersion::Wkt2_2019_Simplified => PJ_WKT_TYPE_PJ_WKT2_2019_SIMPLIFIED,
            WktVersion::Wkt1_Gdal => PJ_WKT_TYPE_PJ_WKT1_GDAL,
            WktVersion::Wkt1_Esri => PJ_WKT_TYPE_PJ_WKT1_ESRI,
        };

        unsafe {
            let wkt = proj_as_wkt(self.ctx(), self.c_proj, wkt_type, proj_options.as_ptr());
            Ok(_string(wkt)?)
        }
    }

    /// Checks whether two proj instances are equivalent.
    /// The comparison_criterion determines how to compare the Proj instances.
    ///
    /// - ComparisonCriterion::Strict
    ///   All properties are identical
    /// - ComparisonCriterion::Equivalent
    ///   The objects are equivalent for the purpose of coordinate operations.
    ///   They can differ by the name of their objects, identifiers, unit or other metadata.
    /// - ComparisonCriterion::EquivalentExceptAxisOrder
    ///   Same as Equivalent, relaxed with an exception that the axis order is ignored.
    ///   Only to be used with DerivedCRS/ProjectedCRS/GeographicCRS
    ///
    pub fn equivalent_to(&self, other: &Proj, comparison_criterion: ComparisonCriterion) -> bool {
        let proj_comparison_criterion = match comparison_criterion {
            ComparisonCriterion::Strict => PJ_COMPARISON_CRITERION_PJ_COMP_STRICT,
            ComparisonCriterion::Equivalent => PJ_COMPARISON_CRITERION_PJ_COMP_EQUIVALENT,
            ComparisonCriterion::EquivalentExceptAxisOrder => {
                PJ_COMPARISON_CRITERION_PJ_COMP_EQUIVALENT_EXCEPT_AXIS_ORDER_GEOGCRS
            }
        };

        let is_equivalent = unsafe {
            proj_is_equivalent_to_with_ctx(
                self.ctx(),
                self.c_proj,
                other.c_proj,
                proj_comparison_criterion,
            )
        };

        is_equivalent == 1
    }
}

#[derive(Default)]
pub struct WktOptions {
    /// Defaults to YES, except for WKT1_ESRI
    multiline: Option<bool>,

    /// Defaults to 4 (when multiline output is on).
    indentation_width: Option<usize>,

    /// In AUTO mode, axis will be output for WKT2 variants, for WKT1_GDAL for ProjectedCRS with
    /// easting/northing ordering (otherwise stripped), but not for WKT1_ESRI. Setting to YES will
    /// output them unconditionally, and to NO will omit them unconditionally.
    output_axis: Option<WktOutputAxis>,

    /// Default is YES. If NO, a Geographic 3D CRS can be for example exported as WKT1_GDAL with
    /// 3 axes, whereas this is normally not allowed.
    strict: Option<bool>,

    /// Default is NO. If set to YES and type == PJ_WKT1_GDAL, a Geographic 3D CRS or a Projected 3D
    /// CRS will be exported as a compound CRS whose vertical part represents an ellipsoidal height
    /// (for example for use with LAS 1.4 WKT1).
    allow_ellipsoidal_height_as_vertical_crs: Option<bool>,

    /// Default is YES starting with PROJ 9.1. Only taken into account with type == PJ_WKT1_ESRI on a Geographic 3D CRS.
    allow_linunit_node: Option<bool>,
}

pub enum WktOutputAxis {
    Auto,
    Yes,
    No,
}

#[allow(non_camel_case_types)]
pub enum WktVersion {
    Wkt2_2015,
    Wkt2_2015_Simplified,
    Wkt2_2019,
    Wkt2_2019_Simplified,
    Wkt1_Gdal,
    Wkt1_Esri,
}

impl convert::TryFrom<&str> for Proj {
    type Error = ProjCreateError;

    /// Create a `Proj` from a PROJ string definition.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::convert::TryFrom;
    ///
    /// let transformer = proj::Proj::try_from(
    ///     "+proj=merc +lat_ts=56.5 +ellps=GRS80"
    /// ).unwrap();
    /// ```
    fn try_from(definition: &str) -> Result<Proj, Self::Error> {
        Proj::new(definition)
    }
}

impl convert::TryFrom<(&str, &str)> for Proj {
    type Error = ProjCreateError;

    /// Create a `Proj` from a source CRS and target CRS.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use std::convert::TryFrom;
    ///
    /// let transformer = proj::Proj::try_from((
    ///     "EPSG:2230",
    ///     "EPSG:26946"
    /// )).unwrap();
    /// ```
    fn try_from((source_crs, target_crs): (&str, &str)) -> Result<Proj, Self::Error> {
        Proj::new_known_crs(source_crs, target_crs, None)
    }
}

/// Info about the current PROJ definition
///
/// [PROJ reference documentation](https://proj.org/development/reference/datatypes.html?highlight=has_inverse#c.PJ_PROJ_INFO)
#[derive(Clone, Debug)]
pub struct ProjInfo {
    pub id: Option<String>,
    pub description: Option<String>,
    pub definition: Option<String>,
    pub has_inverse: bool,
    pub accuracy: f64,
}

impl fmt::Debug for Proj {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let pj_info = self.proj_info();
        f.debug_struct("Proj")
            .field("id", &pj_info.id)
            .field("description", &pj_info.description)
            .field("definition", &pj_info.definition)
            .field("has_inverse", &pj_info.has_inverse)
            .field("accuracy", &pj_info.accuracy)
            .finish()
    }
}

impl Drop for Proj {
    fn drop(&mut self) {
        unsafe {
            // Destroy the PJ before the context: PROJ objects reference their creating context,
            // so it must outlive them. `self.ctx` (a `ProjContext`) is a field, so it is dropped
            // after this explicit body runs, which destroys the context in the right order.
            proj_destroy(self.c_proj);
            // We deliberately do not call proj_cleanup() here. It frees PROJ's process-global
            // resources (the grid and +init file caches), so calling it whenever a single object
            // is dropped clears caches that the next object would otherwise reuse, forcing
            // reloads from disk. PROJ intends it to be called once before process termination,
            // not per object.
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use approx::{AbsDiffEq, RelativeEq};

    #[derive(Debug, Clone, Copy, PartialEq)]
    struct MyPoint {
        x: f64,
        y: f64,
    }

    impl MyPoint {
        fn new(x: f64, y: f64) -> Self {
            MyPoint { x, y }
        }
    }

    impl Coord<f64> for MyPoint {
        fn x(&self) -> f64 {
            self.x
        }

        fn y(&self) -> f64 {
            self.y
        }

        fn from_xy(x: f64, y: f64) -> Self {
            MyPoint { x, y }
        }
    }

    impl AbsDiffEq<Self> for MyPoint {
        type Epsilon = f64;

        fn default_epsilon() -> Self::Epsilon {
            f64::default_epsilon()
        }

        fn abs_diff_eq(&self, other: &Self, epsilon: Self::Epsilon) -> bool {
            self.x().abs_diff_eq(&other.x(), epsilon) && self.y().abs_diff_eq(&other.y(), epsilon)
        }
    }

    impl RelativeEq for MyPoint {
        fn default_max_relative() -> Self::Epsilon {
            f64::default_max_relative()
        }

        fn relative_eq(
            &self,
            other: &Self,
            epsilon: Self::Epsilon,
            max_relative: Self::Epsilon,
        ) -> bool {
            self.x().relative_eq(&other.x(), epsilon, max_relative)
                && self.y().relative_eq(&other.y(), epsilon, max_relative)
        }
    }

    #[cfg(feature = "network")]
    #[test]
    fn test_network_enabled_conversion() {
        // OSGB 1936
        let from = "EPSG:4277";
        // ETRS89
        let to = "EPSG:4258";

        let mut online_builder = ProjBuilder::new();
        let offline_builder = ProjBuilder::new();

        assert!(!online_builder.network_enabled());
        assert!(!offline_builder.network_enabled());

        online_builder.enable_network(true).unwrap();
        assert!(online_builder.network_enabled());
        assert!(!offline_builder.network_enabled());

        // Disable caching to ensure we're accessing the network.
        // Cache is stored in proj's [user writeable directory](https://proj.org/resource_files.html#user-writable-directory)
        online_builder.grid_cache_enable(false);

        // I expected the following call to trigger a download, but it doesn't!
        let online_proj = online_builder.proj_known_crs(from, to, None).unwrap();
        let offline_proj = offline_builder.proj_known_crs(from, to, None).unwrap();

        // download begins here:
        // File to download: uk_os_OSTN15_NTv2_OSGBtoETRS.tif
        let online_t = online_proj
            .convert(MyPoint::new(0.001653, 52.267733))
            .unwrap();
        let offline_t = offline_proj
            .convert(MyPoint::new(0.001653, 52.267733))
            .unwrap();

        // Grid download results in a high-quality OSTN15 conversion
        assert_relative_eq!(online_t.x(), 0.000026091248979289044);
        assert_relative_eq!(online_t.y(), 52.26817146070213);

        // Without the grid download, it's a less precise conversion
        assert_relative_eq!(offline_t.x(), -0.00000014658182154077693);
        assert_relative_eq!(offline_t.y(), 52.26815719726976);
    }

    #[test]
    fn test_definition() {
        let wgs84 = "+proj=longlat +datum=WGS84 +no_defs";
        let proj = Proj::new(wgs84).unwrap();
        assert_eq!(
            proj.def().unwrap(),
            "proj=longlat datum=WGS84 no_defs ellps=WGS84 towgs84=0,0,0"
        );
    }

    #[test]
    fn test_metadata_creation() {
        let wgs84 = "EPSG:4326";
        let epoch = 2021.3;
        let proj = Proj::new(wgs84).unwrap();
        let np = proj.coordinate_metadata_create(epoch).unwrap();
        assert_eq!(np.coordinate_metadata_get_epoch(), 2021.3);
        // The metadata object clones the context, so it owns a distinct one rather than
        // borrowing the shared per-thread context.
        assert_ne!(np.ctx() as usize, proj.ctx() as usize);
    }

    #[test]
    fn test_new_reuses_thread_context() {
        // Every Proj::new on a thread borrows the same per-thread context.
        let a = Proj::new("EPSG:4326").unwrap();
        let b = Proj::new_known_crs("EPSG:4326", "EPSG:3857", None).unwrap();
        assert_eq!(a.ctx(), b.ctx());
    }

    #[test]
    fn test_each_thread_gets_its_own_context() {
        // The shared context is per-thread: each thread must get a distinct context. A barrier
        // keeps every context alive simultaneously while addresses are captured, so a freed
        // context's address cannot be reused by another thread and falsely collide.
        use std::sync::{Arc, Barrier};

        let threads = 4;
        let barrier = Arc::new(Barrier::new(threads + 1));
        let main = Proj::new("EPSG:4326").unwrap();

        let handles: Vec<_> = (0..threads)
            .map(|_| {
                let barrier = Arc::clone(&barrier);
                // Send the context address (usize), not the !Send Proj itself.
                std::thread::spawn(move || {
                    let proj = Proj::new("EPSG:4326").unwrap();
                    let addr = proj.ctx() as usize;
                    barrier.wait();
                    drop(proj);
                    addr
                })
            })
            .collect();

        barrier.wait();
        let mut seen = vec![main.ctx() as usize];
        for handle in handles {
            seen.push(handle.join().unwrap());
        }

        let total = seen.len();
        seen.sort_unstable();
        seen.dedup();
        assert_eq!(
            seen.len(),
            total,
            "each thread should get a distinct context"
        );
    }

    #[test]
    fn test_builder_context_is_not_shared() {
        // ProjBuilder owns its context (it mutates context state), so it must not borrow the
        // shared per-thread context.
        let shared = Proj::new("EPSG:4326").unwrap().ctx() as usize;
        let built = ProjBuilder::new().proj("EPSG:4326").unwrap();
        assert_ne!(built.ctx() as usize, shared);
    }

    #[test]
    fn test_drop_does_not_free_shared_context() {
        // Dropping a Proj must not destroy the shared context other Proj instances still use.
        // Under AddressSanitizer this would surface as a use-after-free if the invariant broke.
        let first = Proj::new("EPSG:4326").unwrap().ctx() as usize;
        for _ in 0..1000 {
            let _ = Proj::new("EPSG:4326").unwrap();
        }
        let transformer = Proj::new_known_crs("EPSG:4326", "EPSG:3857", None).unwrap();
        assert_eq!(transformer.ctx() as usize, first);
        // The shared context is still valid and usable.
        transformer.convert((2.0, 49.0)).unwrap();
    }

    #[test]
    fn test_create_crs_to_crs_from_pj() {
        let from = Proj::new("EPSG:2230").unwrap();
        let to = Proj::new("EPSG:26946").unwrap();

        let transformer = from.create_crs_to_crs_from_pj(&to, None, None).unwrap();
        let result = transformer
            .convert(MyPoint::new(4760096.421921, 3744293.729449))
            .unwrap();

        assert_relative_eq!(result.x(), 1450880.2910605022, epsilon = 1.0e-8);
        assert_relative_eq!(result.y(), 1141263.0111604782, epsilon = 1.0e-8);
        // The transformer clones the source context, so it owns a distinct one.
        assert_ne!(transformer.ctx() as usize, from.ctx() as usize);
    }

    #[test]
    fn test_create_crs_to_crs_from_pj_with_options() {
        // WGS 84 / Equal Earth Americas
        let to = Proj::new("EPSG:8858").unwrap();
        // WGS 84 / Equal Earth Asia-Pacific
        let from = Proj::new("EPSG:8859").unwrap();

        let input = MyPoint::new(0.0, 0.0);

        let transformer = from.create_crs_to_crs_from_pj(&to, None, None).unwrap();
        let result = transformer.convert(input).unwrap();
        assert_relative_eq!(
            result,
            MyPoint::new(-11495972.708144628, 0.0),
            epsilon = 1.0e-8
        );

        let options = vec!["FORCE_OVER=YES"];
        let transformer = from
            .create_crs_to_crs_from_pj(&to, None, Some(options))
            .unwrap();
        let result = transformer.convert(input).unwrap();
        assert_relative_eq!(
            result,
            MyPoint::new(22991945.416289266, 0.0),
            epsilon = 1.0e-8
        );
    }

    #[cfg(feature = "network")]
    #[test]
    fn test_create_crs_to_crs_from_pj_using_builder_epoch() {
        // kind of a kitchen-sink test:
        // we test the epoch addition, metadata creation, and grid download functionality

        // set up points and projections
        let point = (53.333231, 353.729382);
        // these are valid epochs for itrf2014
        let epoch1 = 2010.0;
        let epoch2 = 2022.66;
        let itrf = "EPSG:9000";
        let to = Proj::new("EPSG:7844").unwrap();

        let proj1 = Proj::new(itrf).unwrap();
        let old_epoch = proj1.coordinate_metadata_create(epoch1).unwrap();

        let proj2 = Proj::new(itrf).unwrap();
        let new_epoch = proj2.coordinate_metadata_create(epoch2).unwrap();

        let mut builder1 = ProjBuilder::new();
        builder1.enable_network(true).unwrap();
        // Disable caching to ensure we're accessing the network if need be
        builder1.grid_cache_enable(false);
        let transformer1 = builder1
            .proj_create_crs_to_crs_from_pj(&old_epoch, &to, None, None)
            .unwrap();
        let result1 = transformer1.convert(point).unwrap();

        let mut builder2 = ProjBuilder::new();
        builder2.enable_network(true).unwrap();
        builder2.grid_cache_enable(false);
        let transformer2 = builder2
            .proj_create_crs_to_crs_from_pj(&new_epoch, &to, None, None)
            .unwrap();
        let result2 = transformer2.convert(point).unwrap();
        // these transformation results should not match:
        // the differing epochs introduce a small difference
        assert_ne!(&result1, &result2);
    }

    #[test]
    fn test_debug() {
        let wgs84 = "+proj=longlat +datum=WGS84 +no_defs";
        let proj = Proj::new(wgs84).unwrap();
        let debug_string = format!("{proj:?}");
        assert_eq!(
            "Proj { id: Some(\"longlat\"), description: Some(\"PROJ-based coordinate operation\"), definition: Some(\"proj=longlat datum=WGS84 no_defs ellps=WGS84 towgs84=0,0,0\"), has_inverse: true, accuracy: -1.0 }",
            debug_string
        );
    }

    #[test]
    #[should_panic]
    // This failure is a bug in libproj
    fn test_searchpath() {
        let mut tf = ProjBuilder::new();
        tf.set_search_paths("/foo").unwrap();
        let ipath = tf.lib_info().unwrap().searchpath;
        let pathsep = if cfg!(windows) { ";" } else { ":" };
        let individual: Vec<&str> = ipath.split(pathsep).collect();
        assert_eq!(&individual.last().unwrap(), &&"/foo")
    }
    #[test]
    fn test_set_endpoint() {
        let from = "EPSG:4326";
        let to = "EPSG:4326+3855";
        let mut tf = ProjBuilder::new();
        let ep = tf.get_url_endpoint().unwrap();
        assert_eq!(&ep, "https://cdn.proj.org");
        tf.set_url_endpoint("https://github.com/georust").unwrap();
        let proj = tf.proj_known_crs(from, to, None).unwrap();
        let ep = proj.get_url_endpoint().unwrap();
        // Has the new endpoint propagated to the Proj instance?
        assert_eq!(&ep, "https://github.com/georust");
    }
    #[test]
    fn test_from_crs() {
        let from = "EPSG:2230";
        let to = "EPSG:26946";
        let proj = Proj::new_known_crs(from, to, None).unwrap();
        let t = proj
            .convert(MyPoint::new(4760096.421921, 3744293.729449))
            .unwrap();
        assert_relative_eq!(t.x(), 1450880.2910605022);
        assert_relative_eq!(t.y(), 1141263.0111604782);
    }

    #[test]
    fn test_3d_crs() {
        // Geocentric to geographic 3D is a conversion. The result does not depend on grids or
        // on the operation that PROJ selects.
        let from = "EPSG:4978";
        let to = "EPSG:4979";
        let proj = Proj::new_known_crs(from, to, None).unwrap();
        let t = proj.convert((3968419.4, 379068.0, 4962142.2)).unwrap();

        assert_relative_eq!(t.x(), 5.456403883985, epsilon = 1e-10);
        assert_relative_eq!(t.y(), 51.4100879842336, epsilon = 1e-10);
        assert_relative_eq!(t.z(), 16.7696761460975, epsilon = 1e-6);
    }

    // Geographic 3D to geocentric is a conversion. It uses no grids, so the results are exact.
    const WGS84_A: f64 = 6378137.0;

    #[test]
    fn test_3d_input_height_is_used() {
        let proj = Proj::new_known_crs("EPSG:4979", "EPSG:4978", None).unwrap();
        let t = proj.convert((0.0, 0.0, 100.0)).unwrap();
        assert_relative_eq!(t.0, WGS84_A + 100.0, epsilon = 1e-6);
        assert_relative_eq!(t.1, 0.0, epsilon = 1e-6);
        assert_relative_eq!(t.2, 0.0, epsilon = 1e-6);

        let mut points = [(0.0, 0.0, 100.0), (90.0, 0.0, 50.0)];
        proj.convert_array(&mut points).unwrap();
        assert_relative_eq!(points[0].0, WGS84_A + 100.0, epsilon = 1e-6);
        assert_relative_eq!(points[1].1, WGS84_A + 50.0, epsilon = 1e-6);
    }

    #[test]
    fn test_2d_input_height_is_zero() {
        let proj = Proj::new_known_crs("EPSG:4979", "EPSG:4978", None).unwrap();
        let t = proj.convert(MyPoint::new(0.0, 0.0)).unwrap();
        assert_relative_eq!(t.x, WGS84_A, epsilon = 1e-6);
        assert_relative_eq!(t.y, 0.0, epsilon = 1e-6);
    }

    // A Helmert transformation with an X translation rate of 1 m per year from the 2000 epoch.
    const HELMERT_RATE: &str = "+proj=helmert +x=0 +dx=1 +t_epoch=2000";

    #[test]
    fn test_time_is_used_and_returned() {
        let proj = Proj::new(HELMERT_RATE).unwrap();
        let t = proj.convert((0.0, 0.0, 0.0, 2010.0)).unwrap();
        assert_relative_eq!(t.0, 10.0, epsilon = 1e-9);
        assert_relative_eq!(t.3, 2010.0);

        let mut points = [(0.0, 0.0, 0.0, 2005.0), (0.0, 0.0, 0.0, 1990.0)];
        proj.convert_array(&mut points).unwrap();
        assert_relative_eq!(points[0].0, 5.0, epsilon = 1e-9);
        assert_relative_eq!(points[1].0, -10.0, epsilon = 1e-9);
        assert_relative_eq!(points[1].3, 1990.0);
    }

    #[test]
    fn test_default_time_applies_no_shift() {
        let proj = Proj::new(HELMERT_RATE).unwrap();
        let t = proj.convert((0.0, 0.0, 0.0)).unwrap();
        assert_relative_eq!(t.0, 0.0, epsilon = 1e-9);
        let t = proj.convert((0.0f32, 0.0f32)).unwrap();
        assert_relative_eq!(t.0, 0.0, epsilon = 1e-6);
    }

    #[test]
    fn test_3d_type_without_from_xyz_discards_height() {
        struct HeightIn(f64, f64, f64);
        impl Coord<f64> for HeightIn {
            fn x(&self) -> f64 {
                self.0
            }
            fn y(&self) -> f64 {
                self.1
            }
            fn z(&self) -> f64 {
                self.2
            }
            fn from_xy(x: f64, y: f64) -> Self {
                HeightIn(x, y, f64::NAN)
            }
        }
        let proj = Proj::new_known_crs("EPSG:4979", "EPSG:4978", None).unwrap();
        let t = proj.convert(HeightIn(0.0, 0.0, 100.0)).unwrap();
        assert_relative_eq!(t.0, WGS84_A + 100.0, epsilon = 1e-6);
        assert!(t.2.is_nan());
    }

    // The WGS84 semi-minor axis.
    const WGS84_B: f64 = 6356752.314245179;

    #[test]
    fn test_3d_projection_height_is_used_and_returned() {
        let proj = Proj::new("+proj=cart +ellps=WGS84").unwrap();

        // At the north pole, the geocentric Z is the semi-minor axis plus the height.
        let t = proj
            .project((0.0, std::f64::consts::FRAC_PI_2, 100.0), false)
            .unwrap();
        assert_relative_eq!(t.0, 0.0, epsilon = 1e-6);
        assert_relative_eq!(t.1, 0.0, epsilon = 1e-6);
        assert_relative_eq!(t.2, WGS84_B + 100.0, epsilon = 1e-6);

        let mut points = [(WGS84_A + 100.0, 0.0, 0.0), (0.0, 0.0, WGS84_B + 50.0)];
        proj.project_array(&mut points, true).unwrap();
        assert_relative_eq!(points[0].2, 100.0, epsilon = 1e-6);
        assert_relative_eq!(points[1].1, std::f64::consts::FRAC_PI_2, epsilon = 1e-9);
        assert_relative_eq!(points[1].2, 50.0, epsilon = 1e-6);
    }

    #[test]
    fn test_from_crs_nul_error() {
        match Proj::new_known_crs("\0", "EPSG:4326", None) {
            Err(ProjCreateError::ArgumentNulError(_)) => (),
            _ => unreachable!(),
        }

        match Proj::new_known_crs("EPSG:4326", "\0", None) {
            Err(ProjCreateError::ArgumentNulError(_)) => (),
            _ => unreachable!(),
        }
    }

    #[test]
    fn test_from_crs_error() {
        match Proj::new_known_crs("EPSG:4326", "🦀", None) {
            Err(ProjCreateError::ProjError(..)) => (),
            _ => unreachable!(),
        }

        match Proj::new_known_crs("🦀", "EPSG:4326", None) {
            Err(ProjCreateError::ProjError(..)) => (),
            _ => unreachable!(),
        }
    }

    #[test]
    // Carry out a projection from geodetic coordinates
    fn test_projection() {
        let stereo70 = Proj::new(
            "+proj=sterea +lat_0=46 +lon_0=25 +k=0.99975 +x_0=500000 +y_0=500000
            +ellps=krass +towgs84=33.4,-146.6,-76.3,-0.359,-0.053,0.844,-0.84 +units=m +no_defs",
        )
        .unwrap();
        // Geodetic -> Pulkovo 1942(58) / Stereo70 (EPSG 3844)
        let t = stereo70
            .project(MyPoint::new(0.436332, 0.802851), false)
            .unwrap();
        assert_relative_eq!(t.x(), 500119.7035366755, epsilon = 1e-5);
        assert_relative_eq!(t.y(), 500027.77901023754, epsilon = 1e-5);
    }
    #[test]
    // Carry out an inverse projection to geodetic coordinates
    fn test_inverse_projection() {
        let stereo70 = Proj::new(
            "+proj=sterea +lat_0=46 +lon_0=25 +k=0.99975 +x_0=500000 +y_0=500000
            +ellps=krass +towgs84=33.4,-146.6,-76.3,-0.359,-0.053,0.844,-0.84 +units=m +no_defs",
        )
        .unwrap();
        // Pulkovo 1942(58) / Stereo70 (EPSG 3844) -> Geodetic
        let t = stereo70
            .project(MyPoint::new(500119.70352012233, 500027.77896348457), true)
            .unwrap();
        assert_relative_eq!(t.x(), 0.436332000136988, epsilon = 1e-15);
        assert_relative_eq!(t.y(), 0.802851000011051, epsilon = 1e-15);
    }
    #[test]
    // Carry out an inverse projection to geodetic coordinates
    fn test_london_inverse() {
        let osgb36 = Proj::new(
            "
            +proj=tmerc +lat_0=49 +lon_0=-2 +k=0.9996012717 +x_0=400000 +y_0=-100000 +ellps=airy
            +towgs84=446.448,-125.157,542.06,0.15,0.247,0.842,-20.489 +units=m +no_defs
            ",
        )
        .unwrap();
        // OSGB36 (EPSG 27700) -> Geodetic
        let t = osgb36
            .project(MyPoint::new(548295.39, 182498.46), true)
            .unwrap();
        assert_relative_eq!(t.x(), 0.0023755864830313977);
        assert_relative_eq!(t.y(), 0.89922748952037);
    }
    #[test]
    // Carry out a conversion from NAD83 feet (EPSG 2230) to NAD83 metres (EPSG 26946)
    fn test_conversion() {
        // Generated by PROJ by specifying "from" and "to" EPSG codes and calling def()
        let projstring = "
            proj=pipeline step proj=unitconvert xy_in=us-ft
            xy_out=m step inv proj=lcc lat_0=32.1666666666667
            lon_0=-116.25 lat_1=33.8833333333333 lat_2=32.7833333333333
            x_0=2000000.0001016 y_0=500000.0001016 ellps=GRS80 step proj=lcc lat_0=32.1666666666667
            lon_0=-116.25 lat_1=33.8833333333333 lat_2=32.7833333333333 x_0=2000000 y_0=500000
            ellps=GRS80
            ";
        let nad83_m = Proj::new(projstring).unwrap();
        println!("{:?}", nad83_m.def().unwrap());
        // Presidio, San Francisco
        let t = nad83_m
            .convert(MyPoint::new(4760096.421921, 3744293.729449))
            .unwrap();
        assert_relative_eq!(t.x(), 1450880.2910605022);
        assert_relative_eq!(t.y(), 1141263.0111604782);
    }

    #[test]
    // Test that instantiation fails wth bad proj string input
    fn test_init_error() {
        match Proj::new("🦀") {
            Err(ProjCreateError::ProjError(_)) => (),
            _ => unreachable!(),
        }
    }

    #[test]
    // Test that instantiation fails wth bad proj string input
    fn test_init_error_nul() {
        match Proj::new("\0") {
            Err(ProjCreateError::ArgumentNulError(_)) => (),
            _ => unreachable!(),
        }
    }

    #[test]
    fn test_conversion_error() {
        // because step 1 isn't an inverse conversion, it's expecting lon lat input
        let nad83_m = Proj::new(
            "+proj=geos +lon_0=0.00 +lat_0=0.00 +a=6378169.00 +b=6356583.80 +h=35785831.0",
        )
        .unwrap();
        let err = nad83_m
            .convert(MyPoint::new(4760096.421921, 3744293.729449))
            .unwrap_err();
        assert_eq!(
            "The conversion failed with the following error: Invalid coordinate",
            err.to_string()
        );
    }

    #[test]
    fn test_error_recovery() {
        let nad83_m = Proj::new(
            "+proj=geos +lon_0=0.00 +lat_0=0.00 +a=6378169.00 +b=6356583.80 +h=35785831.0",
        )
        .unwrap();

        // we expect this first conversion to fail (copied from above test case)
        assert!(
            nad83_m
                .convert(MyPoint::new(4760096.421921, 3744293.729449))
                .is_err()
        );

        // but a subsequent valid conversion should still be successful
        assert!(nad83_m.convert(MyPoint::new(0.0, 0.0)).is_ok());

        // also test with project() function
        assert!(
            nad83_m
                .project(MyPoint::new(99999.0, 99999.0), false)
                .is_err()
        );
        assert!(nad83_m.project(MyPoint::new(0.0, 0.0), false).is_ok());
    }

    #[test]
    fn test_array_convert() {
        let from = "EPSG:2230";
        let to = "EPSG:26946";
        let ft_to_m = Proj::new_known_crs(from, to, None).unwrap();
        let mut v = vec![
            MyPoint::new(4760096.421921, 3744293.729449),
            MyPoint::new(4760197.421921, 3744394.729449),
        ];
        ft_to_m.convert_array(&mut v).unwrap();
        assert_relative_eq!(v[0].x(), 1450880.2910605022f64);
        assert_relative_eq!(v[1].y(), 1141293.7960220438, epsilon = 1e-8);
    }

    #[test]
    // Ensure that input and output order are normalised to Lon, Lat / Easting Northing
    // Without normalisation this test would fail, as EPSG:4326 expects Lat, Lon input order.
    fn test_input_order() {
        let from = "EPSG:4326";
        let to = "EPSG:2230";
        let to_feet = Proj::new_known_crs(from, to, None).unwrap();
        // 👽
        let usa_m = MyPoint::new(-115.797615, 37.2647978);
        let usa_ft = to_feet.convert(usa_m).unwrap();
        assert_relative_eq!(6693625.67217475, usa_ft.x());
        assert_relative_eq!(3497301.5918027232, usa_ft.y(), epsilon = 1e-8);
    }

    #[test]
    fn test_area_of_use() {
        let proj = Proj::new("EPSG:3035").unwrap();
        let (area, name) = proj.area_of_use().unwrap();
        let area = area.unwrap();
        let name = name.unwrap();
        assert_eq!(area.west, -35.58);
        assert_eq!(area.south, 24.6);
        assert_eq!(area.east, 44.83);
        assert_eq!(area.north, 84.73);
        assert!(name.contains("Europe"));
    }

    #[test]
    fn test_area_limits_operations() {
        // NAD27 to WGS84 uses a different operation in each region. An area of use in Alaska
        // excludes the operations that apply to a point in Texas.
        let texas = (-100.0, 30.0);
        let alaska = Some(Area::new(-170.0, 54.0, -130.0, 71.0));

        let unrestricted = Proj::new_known_crs("EPSG:4267", "EPSG:4326", None).unwrap();
        let restricted = Proj::new_known_crs("EPSG:4267", "EPSG:4326", alaska).unwrap();
        assert_ne!(
            unrestricted.convert(texas).unwrap(),
            restricted.convert(texas).unwrap()
        );

        let from = Proj::new("EPSG:4267").unwrap();
        let to = Proj::new("EPSG:4326").unwrap();
        let unrestricted = from.create_crs_to_crs_from_pj(&to, None, None).unwrap();
        let restricted = from.create_crs_to_crs_from_pj(&to, alaska, None).unwrap();
        // This path does not normalise the axis order, so EPSG:4267 expects latitude first.
        let texas = (texas.1, texas.0);
        assert_ne!(
            unrestricted.convert(texas).unwrap(),
            restricted.convert(texas).unwrap()
        );
    }

    #[test]
    fn test_identifiers() {
        let proj = Proj::new("EPSG:3035").unwrap();
        let ids = proj.identifiers().unwrap();
        assert_eq!(
            ids,
            vec![Identifier {
                auth_name: "EPSG".to_string(),
                code: "3035".to_string(),
            }]
        );
        assert_eq!(ids[0].to_string(), "EPSG:3035");
    }

    #[test]
    fn test_identifiers_none() {
        let proj = Proj::new("+proj=merc +ellps=WGS84 +type=crs").unwrap();
        assert!(proj.identifiers().unwrap().is_empty());
    }

    #[test]
    fn test_identify() {
        let proj = Proj::new("+proj=utm +zone=31 +datum=WGS84 +type=crs").unwrap();
        let candidates = proj.identify(Some("EPSG")).unwrap();
        assert!(!candidates.is_empty());
        let (best, confidence) = &candidates[0];
        assert_eq!(best.identifiers().unwrap()[0].to_string(), "EPSG:32631");
        assert!((0..=100).contains(confidence));
        // The candidates are in order of decreasing confidence.
        assert!(candidates.windows(2).all(|pair| pair[0].1 >= pair[1].1));
    }

    #[test]
    fn test_identify_not_a_crs() {
        let proj = Proj::new_known_crs("EPSG:4326", "EPSG:3857", None).unwrap();
        assert!(matches!(proj.identify(None), Err(ProjError::Identify)));
    }

    #[test]
    fn test_projjson() {
        let from = "EPSG:2230";
        let to = "EPSG:26946";
        let ft_to_m = Proj::new_known_crs(from, to, None).unwrap();

        let default_output = ft_to_m.to_projjson(None, None, None).unwrap();
        assert!(default_output.contains("\n"));
        // NOTE: Brittle! This will break if the default schema version gets bumped.
        // Just bump the tests expectation here when that happens.
        assert!(default_output.contains("https://proj.org/schemas/v0.7/projjson.schema.json"));

        // Because libproj has been fussy about passing empty options strings we're testing both
        let options_output = ft_to_m
            .to_projjson(
                Some(false),
                None,
                Some("https://proj.org/schemas/v0.6/projjson.schema.json"),
            )
            .unwrap();
        assert!(!options_output.contains("\n"));
        assert!(options_output.contains("https://proj.org/schemas/v0.6/projjson.schema.json"));
    }

    #[test]
    fn test_wkt() {
        let proj = Proj::new("EPSG:4326").unwrap();
        let wkt = proj
            .as_wkt(
                Some(WktVersion::Wkt2_2019),
                Some(WktOptions {
                    multiline: Some(false),
                    ..Default::default()
                }),
            )
            .unwrap();

        assert_eq!(
            wkt,
            r#"GEOGCRS["WGS 84",ENSEMBLE["World Geodetic System 1984 ensemble",MEMBER["World Geodetic System 1984 (Transit)"],MEMBER["World Geodetic System 1984 (G730)"],MEMBER["World Geodetic System 1984 (G873)"],MEMBER["World Geodetic System 1984 (G1150)"],MEMBER["World Geodetic System 1984 (G1674)"],MEMBER["World Geodetic System 1984 (G1762)"],MEMBER["World Geodetic System 1984 (G2139)"],MEMBER["World Geodetic System 1984 (G2296)"],ELLIPSOID["WGS 84",6378137,298.257223563,LENGTHUNIT["metre",1]],ENSEMBLEACCURACY[2.0]],PRIMEM["Greenwich",0,ANGLEUNIT["degree",0.0174532925199433]],CS[ellipsoidal,2],AXIS["geodetic latitude (Lat)",north,ORDER[1],ANGLEUNIT["degree",0.0174532925199433]],AXIS["geodetic longitude (Lon)",east,ORDER[2],ANGLEUNIT["degree",0.0174532925199433]],USAGE[SCOPE["Horizontal component of 3D system."],AREA["World."],BBOX[-90,-180,90,180]],ID["EPSG",4326]]"#
        );
    }

    #[test]
    fn test_equivalent_to() {
        // Compare same CRS
        let crs1 = Proj::new("EPSG:4326").unwrap();
        let crs2 = Proj::new("EPSG:4326").unwrap();

        assert!(crs1.equivalent_to(&crs2, ComparisonCriterion::Strict));
        assert!(crs1.equivalent_to(&crs2, ComparisonCriterion::Equivalent));
        assert!(crs1.equivalent_to(&crs2, ComparisonCriterion::EquivalentExceptAxisOrder));

        // Compare similar crs, with different axis order
        let crs3 = Proj::new("OGC:CRS84").unwrap();

        assert!(!crs1.equivalent_to(&crs3, ComparisonCriterion::Strict));
        assert!(!crs1.equivalent_to(&crs3, ComparisonCriterion::Equivalent));
        assert!(crs1.equivalent_to(&crs3, ComparisonCriterion::EquivalentExceptAxisOrder));

        // Compare clearly different CRS
        let crs4 = Proj::new("EPSG:3857").unwrap();

        assert!(!crs1.equivalent_to(&crs4, ComparisonCriterion::Strict));
        assert!(!crs1.equivalent_to(&crs4, ComparisonCriterion::Equivalent));
        assert!(!crs1.equivalent_to(&crs4, ComparisonCriterion::EquivalentExceptAxisOrder));
    }
}
