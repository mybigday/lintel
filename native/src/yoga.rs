//! Minimal FFI to the Yoga C API (compiled from react-native's copy by build.rs).
#![allow(non_snake_case, dead_code)]

use std::ffi::c_void;

pub type NodeRef = *mut c_void;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Size {
    pub width: f32,
    pub height: f32,
}

pub type MeasureFunc = extern "C" fn(NodeRef, f32, i32, f32, i32) -> Size;

pub const UNDEFINED: f32 = f32::NAN;

// Enum values, in the order of YGEnums.h.
pub mod edge {
    pub const LEFT: i32 = 0;
    pub const TOP: i32 = 1;
    pub const RIGHT: i32 = 2;
    pub const BOTTOM: i32 = 3;
    pub const START: i32 = 4;
    pub const END: i32 = 5;
    pub const HORIZONTAL: i32 = 6;
    pub const VERTICAL: i32 = 7;
    pub const ALL: i32 = 8;
}
pub mod measure_mode {
    pub const UNDEFINED: i32 = 0;
    pub const EXACTLY: i32 = 1;
    pub const AT_MOST: i32 = 2;
}
pub const GUTTER_COLUMN: i32 = 0;
pub const GUTTER_ROW: i32 = 1;
pub const GUTTER_ALL: i32 = 2;

extern "C" {
    pub fn YGNodeNew() -> NodeRef;
    pub fn YGNodeFree(node: NodeRef);
    pub fn YGNodeCalculateLayout(node: NodeRef, width: f32, height: f32, direction: i32);
    pub fn YGNodeMarkDirty(node: NodeRef);
    pub fn YGNodeInsertChild(node: NodeRef, child: NodeRef, index: usize);
    pub fn YGNodeRemoveChild(node: NodeRef, child: NodeRef);
    pub fn YGNodeGetChildCount(node: NodeRef) -> usize;
    pub fn YGNodeGetParent(node: NodeRef) -> NodeRef;
    pub fn YGNodeSetContext(node: NodeRef, ctx: *mut c_void);
    pub fn YGNodeGetContext(node: NodeRef) -> *mut c_void;
    pub fn YGNodeSetMeasureFunc(node: NodeRef, f: Option<MeasureFunc>);
    pub fn YGNodeSetNodeType(node: NodeRef, t: i32);
    pub fn YGNodeGetHasNewLayout(node: NodeRef) -> bool;
    pub fn YGNodeSetHasNewLayout(node: NodeRef, v: bool);

    pub fn YGNodeLayoutGetLeft(node: NodeRef) -> f32;
    pub fn YGNodeLayoutGetTop(node: NodeRef) -> f32;
    pub fn YGNodeLayoutGetWidth(node: NodeRef) -> f32;
    pub fn YGNodeLayoutGetHeight(node: NodeRef) -> f32;
    pub fn YGNodeLayoutGetBorder(node: NodeRef, edge: i32) -> f32;
    pub fn YGNodeLayoutGetPadding(node: NodeRef, edge: i32) -> f32;

    pub fn YGNodeStyleSetDirection(node: NodeRef, v: i32);
    pub fn YGNodeStyleSetFlexDirection(node: NodeRef, v: i32);
    pub fn YGNodeStyleSetJustifyContent(node: NodeRef, v: i32);
    pub fn YGNodeStyleSetAlignContent(node: NodeRef, v: i32);
    pub fn YGNodeStyleSetAlignItems(node: NodeRef, v: i32);
    pub fn YGNodeStyleSetAlignSelf(node: NodeRef, v: i32);
    pub fn YGNodeStyleSetPositionType(node: NodeRef, v: i32);
    pub fn YGNodeStyleSetFlexWrap(node: NodeRef, v: i32);
    pub fn YGNodeStyleSetOverflow(node: NodeRef, v: i32);
    pub fn YGNodeStyleSetDisplay(node: NodeRef, v: i32);
    pub fn YGNodeStyleSetFlex(node: NodeRef, v: f32);
    pub fn YGNodeStyleSetFlexGrow(node: NodeRef, v: f32);
    pub fn YGNodeStyleSetFlexShrink(node: NodeRef, v: f32);
    pub fn YGNodeStyleSetFlexBasis(node: NodeRef, v: f32);
    pub fn YGNodeStyleSetFlexBasisPercent(node: NodeRef, v: f32);
    pub fn YGNodeStyleSetFlexBasisAuto(node: NodeRef);
    pub fn YGNodeStyleSetPosition(node: NodeRef, edge: i32, v: f32);
    pub fn YGNodeStyleSetPositionPercent(node: NodeRef, edge: i32, v: f32);
    pub fn YGNodeStyleSetPositionAuto(node: NodeRef, edge: i32);
    pub fn YGNodeStyleSetMargin(node: NodeRef, edge: i32, v: f32);
    pub fn YGNodeStyleSetMarginPercent(node: NodeRef, edge: i32, v: f32);
    pub fn YGNodeStyleSetMarginAuto(node: NodeRef, edge: i32);
    pub fn YGNodeStyleSetPadding(node: NodeRef, edge: i32, v: f32);
    pub fn YGNodeStyleSetPaddingPercent(node: NodeRef, edge: i32, v: f32);
    pub fn YGNodeStyleSetBorder(node: NodeRef, edge: i32, v: f32);
    pub fn YGNodeStyleSetGap(node: NodeRef, gutter: i32, v: f32);
    pub fn YGNodeStyleSetWidth(node: NodeRef, v: f32);
    pub fn YGNodeStyleSetWidthPercent(node: NodeRef, v: f32);
    pub fn YGNodeStyleSetWidthAuto(node: NodeRef);
    pub fn YGNodeStyleSetHeight(node: NodeRef, v: f32);
    pub fn YGNodeStyleSetHeightPercent(node: NodeRef, v: f32);
    pub fn YGNodeStyleSetHeightAuto(node: NodeRef);
    pub fn YGNodeStyleSetMinWidth(node: NodeRef, v: f32);
    pub fn YGNodeStyleSetMinWidthPercent(node: NodeRef, v: f32);
    pub fn YGNodeStyleSetMinHeight(node: NodeRef, v: f32);
    pub fn YGNodeStyleSetMinHeightPercent(node: NodeRef, v: f32);
    pub fn YGNodeStyleSetMaxWidth(node: NodeRef, v: f32);
    pub fn YGNodeStyleSetMaxWidthPercent(node: NodeRef, v: f32);
    pub fn YGNodeStyleSetMaxHeight(node: NodeRef, v: f32);
    pub fn YGNodeStyleSetMaxHeightPercent(node: NodeRef, v: f32);
    pub fn YGNodeStyleSetAspectRatio(node: NodeRef, v: f32);
}

/// A layout value as JS sends it.
#[derive(Clone, Copy, Debug)]
pub enum Dim {
    Undefined,
    Point(f32),
    Percent(f32),
    Auto,
}

macro_rules! dim_setter {
    ($name:ident, $pt:ident, $pct:ident, $auto:ident) => {
        pub unsafe fn $name(node: NodeRef, d: Dim) {
            match d {
                Dim::Undefined => $pt(node, UNDEFINED),
                Dim::Point(v) => $pt(node, v),
                Dim::Percent(v) => $pct(node, v),
                Dim::Auto => $auto(node),
            }
        }
    };
    ($name:ident, $pt:ident, $pct:ident) => {
        pub unsafe fn $name(node: NodeRef, d: Dim) {
            match d {
                Dim::Undefined | Dim::Auto => $pt(node, UNDEFINED),
                Dim::Point(v) => $pt(node, v),
                Dim::Percent(v) => $pct(node, v),
            }
        }
    };
}

dim_setter!(
    set_width,
    YGNodeStyleSetWidth,
    YGNodeStyleSetWidthPercent,
    YGNodeStyleSetWidthAuto
);
dim_setter!(
    set_height,
    YGNodeStyleSetHeight,
    YGNodeStyleSetHeightPercent,
    YGNodeStyleSetHeightAuto
);
dim_setter!(
    set_min_width,
    YGNodeStyleSetMinWidth,
    YGNodeStyleSetMinWidthPercent
);
dim_setter!(
    set_min_height,
    YGNodeStyleSetMinHeight,
    YGNodeStyleSetMinHeightPercent
);
dim_setter!(
    set_max_width,
    YGNodeStyleSetMaxWidth,
    YGNodeStyleSetMaxWidthPercent
);
dim_setter!(
    set_max_height,
    YGNodeStyleSetMaxHeight,
    YGNodeStyleSetMaxHeightPercent
);
dim_setter!(
    set_flex_basis,
    YGNodeStyleSetFlexBasis,
    YGNodeStyleSetFlexBasisPercent,
    YGNodeStyleSetFlexBasisAuto
);

pub unsafe fn set_position(node: NodeRef, edge: i32, d: Dim) {
    match d {
        Dim::Undefined => YGNodeStyleSetPosition(node, edge, UNDEFINED),
        Dim::Point(v) => YGNodeStyleSetPosition(node, edge, v),
        Dim::Percent(v) => YGNodeStyleSetPositionPercent(node, edge, v),
        Dim::Auto => YGNodeStyleSetPositionAuto(node, edge),
    }
}

pub unsafe fn set_margin(node: NodeRef, edge: i32, d: Dim) {
    match d {
        Dim::Undefined => YGNodeStyleSetMargin(node, edge, UNDEFINED),
        Dim::Point(v) => YGNodeStyleSetMargin(node, edge, v),
        Dim::Percent(v) => YGNodeStyleSetMarginPercent(node, edge, v),
        Dim::Auto => YGNodeStyleSetMarginAuto(node, edge),
    }
}

pub unsafe fn set_padding(node: NodeRef, edge: i32, d: Dim) {
    match d {
        Dim::Undefined | Dim::Auto => YGNodeStyleSetPadding(node, edge, UNDEFINED),
        Dim::Point(v) => YGNodeStyleSetPadding(node, edge, v),
        Dim::Percent(v) => YGNodeStyleSetPaddingPercent(node, edge, v),
    }
}

/// Map an RN style enum string to the Yoga enum value. None means "reset to default".
pub fn enum_value(prop: &str, value: Option<&str>) -> Option<i32> {
    let v = value?;
    Some(match (prop, v) {
        ("flexDirection", "column") => 0,
        ("flexDirection", "column-reverse") => 1,
        ("flexDirection", "row") => 2,
        ("flexDirection", "row-reverse") => 3,
        ("flexWrap", "nowrap") => 0,
        ("flexWrap", "wrap") => 1,
        ("flexWrap", "wrap-reverse") => 2,
        ("justifyContent", "flex-start") | ("justifyContent", "start") => 0,
        ("justifyContent", "center") => 1,
        ("justifyContent", "flex-end") | ("justifyContent", "end") => 2,
        ("justifyContent", "space-between") => 3,
        ("justifyContent", "space-around") => 4,
        ("justifyContent", "space-evenly") => 5,
        (_, "auto") => 0,
        (_, "flex-start") | (_, "start") => 1,
        (_, "center") => 2,
        (_, "flex-end") | (_, "end") => 3,
        (_, "stretch") => 4,
        (_, "baseline") => 5,
        (_, "space-between") => 6,
        (_, "space-around") => 7,
        (_, "space-evenly") => 8,
        ("position", "static") => 0,
        ("position", "relative") => 1,
        ("position", "absolute") => 2,
        ("display", "flex") => 0,
        ("display", "none") => 1,
        ("display", "contents") => 2,
        ("overflow", "visible") => 0,
        ("overflow", "hidden") => 1,
        ("overflow", "scroll") => 2,
        ("direction", "inherit") => 0,
        ("direction", "ltr") => 1,
        ("direction", "rtl") => 2,
        _ => return None,
    })
}
