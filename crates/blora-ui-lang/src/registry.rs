// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! The single source of truth for component signatures and built-in functions.
//!
//! Validation, the Rust evaluator and the generated system prompt all read
//! from this table, so what the model is told and what a renderer accepts
//! cannot drift apart.

/// One positional parameter of a component call.
#[derive(Clone, Copy, Debug)]
pub struct Param {
    pub name: &'static str,
    pub optional: bool,
    /// Accepted literal string values, when the parameter is an enum.
    pub choices: &'static [&'static str],
}

const fn req(name: &'static str) -> Param {
    Param {
        name,
        optional: false,
        choices: &[],
    }
}

const fn opt(name: &'static str) -> Param {
    Param {
        name,
        optional: true,
        choices: &[],
    }
}

const fn choice(name: &'static str, optional: bool, choices: &'static [&'static str]) -> Param {
    Param {
        name,
        optional,
        choices,
    }
}

/// A component signature.
#[derive(Clone, Copy, Debug)]
pub struct ComponentSpec {
    pub name: &'static str,
    pub params: &'static [Param],
    pub summary: &'static str,
    /// `inputs` components bind to `$variables` and have a value slot.
    pub is_input: bool,
    /// `drawing` components only render inside `Svg`.
    pub is_drawing: bool,
}

const JUSTIFY: &[&str] = &["start", "center", "end", "between"];
const COLORS: &[&str] = &[
    "ink", "muted", "faint", "surface", "info", "success", "warning", "danger", "purple", "pink",
    "chart1", "chart2", "chart3", "chart4", "chart5", "chart6",
];
const BADGE_COLORS: &[&str] = &[
    "neutral", "info", "success", "warning", "danger", "purple", "pink",
];
const RADIUS: &[&str] = &["sm", "md", "lg", "xl", "full"];
const SIZES: &[&str] = &["xs", "sm", "md", "lg", "xl", "2xl", "3xl"];
const TEXT_WEIGHTS: &[&str] = &["normal", "medium", "semibold"];
const BUTTON_VARIANTS: &[&str] = &["solid", "outline", "soft", "ghost"];
const ALIGNS: &[&str] = &["start", "center", "end", "stretch"];
const RADIO_VARIANTS: &[&str] = &["list", "pills", "cards"];
const TEXT_ANCHORS: &[&str] = &["start", "middle", "end"];
const CARD_VARIANTS: &[&str] = &["outline", "soft"];
const ICON_SIZES: &[&str] = &["sm", "md", "lg", "xl"];

/// All components this build can render, in prompt order.
pub const COMPONENTS: &[ComponentSpec] = &[
    // Layout
    ComponentSpec {
        name: "Col",
        params: &[req("children"), opt("gap"), choice("align", true, ALIGNS)],
        summary: "Vertical layout. Without gap it spaces blocks like an article.",
        is_input: false,
        is_drawing: false,
    },
    ComponentSpec {
        name: "Row",
        params: &[
            req("children"),
            opt("gap"),
            choice("align", true, ALIGNS),
            choice("justify", true, JUSTIFY),
            opt("wrap"),
        ],
        summary: "Horizontal layout; items are vertically centered.",
        is_input: false,
        is_drawing: false,
    },
    ComponentSpec {
        name: "Box",
        params: &[
            opt("children"),
            choice("direction", true, &["row", "col"]),
            opt("gap"),
            opt("padding"),
            choice("background", true, COLORS),
            choice("radius", true, RADIUS),
            opt("border"),
            opt("width"),
            opt("height"),
            opt("flex"),
            choice("align", true, ALIGNS),
            choice("justify", true, JUSTIFY),
            opt("wrap"),
        ],
        summary: "Flex container, a column by default. background, radius and border style the panel.",
        is_input: false,
        is_drawing: false,
    },
    ComponentSpec {
        name: "Grid",
        params: &[
            req("children"),
            opt("columns"),
            opt("minChildWidth"),
            opt("gap"),
        ],
        summary: "Equal columns, 1 to 12 (default 2). With minChildWidth (px), columns drop on narrow screens.",
        is_input: false,
        is_drawing: false,
    },
    ComponentSpec {
        name: "Card",
        params: &[
            req("children"),
            choice("variant", true, CARD_VARIANTS),
            opt("gap"),
            opt("padding"),
        ],
        summary: "Calm paper panel; outline is the default, soft is a floating liquid-glass panel for control groups.",
        is_input: false,
        is_drawing: false,
    },
    ComponentSpec {
        name: "Carousel",
        params: &[req("children"), opt("itemWidth"), opt("gap")],
        summary: "Horizontal row that scrolls and snaps, each child an item itemWidth px wide (default 240).",
        is_input: false,
        is_drawing: false,
    },
    ComponentSpec {
        name: "Popover",
        params: &[req("trigger"), req("content")],
        summary: "Shows content in a small panel when the trigger is clicked. The trigger is text or an Icon, never a Button.",
        is_input: false,
        is_drawing: false,
    },
    ComponentSpec {
        name: "Divider",
        params: &[],
        summary: "A thin horizontal rule between blocks.",
        is_input: false,
        is_drawing: false,
    },
    ComponentSpec {
        name: "Spacer",
        params: &[],
        summary: "Fills the free space in a Row.",
        is_input: false,
        is_drawing: false,
    },
    // Text
    ComponentSpec {
        name: "Title",
        params: &[
            req("text"),
            choice("size", true, SIZES),
            choice("color", true, COLORS),
        ],
        summary: "Heading; md for a card title, lg for a section, 2xl for a big number.",
        is_input: false,
        is_drawing: false,
    },
    ComponentSpec {
        name: "Text",
        params: &[
            req("text"),
            choice("size", true, &["xs", "sm", "md", "lg"]),
            choice("color", true, COLORS),
            choice("weight", true, TEXT_WEIGHTS),
            opt("italic"),
            opt("lineThrough"),
            opt("tabularNums"),
            opt("maxLines"),
        ],
        summary: "Paragraph; supports **bold**, *italic*, `code` and [links](https://...). text may be a list mixing strings and inline components.",
        is_input: false,
        is_drawing: false,
    },
    ComponentSpec {
        name: "Caption",
        params: &[req("text"), choice("color", true, COLORS)],
        summary: "Small secondary text.",
        is_input: false,
        is_drawing: false,
    },
    ComponentSpec {
        name: "Label",
        params: &[req("text")],
        summary: "Field or group label.",
        is_input: false,
        is_drawing: false,
    },
    ComponentSpec {
        name: "Badge",
        params: &[
            req("text"),
            choice("color", true, BADGE_COLORS),
            opt("icon"),
        ],
        summary: "Pill tag; icon is an optional leading lucide name.",
        is_input: false,
        is_drawing: false,
    },
    ComponentSpec {
        name: "Link",
        params: &[req("text"), req("url")],
        summary: "Opens an http(s) URL in a new tab.",
        is_input: false,
        is_drawing: false,
    },
    ComponentSpec {
        name: "List",
        params: &[
            req("items"),
            choice("variant", true, &["bullet", "number", "timeline"]),
        ],
        summary: "Bulleted, numbered or timeline list.",
        is_input: false,
        is_drawing: false,
    },
    ComponentSpec {
        name: "ListItem",
        params: &[req("text"), opt("detail")],
        summary: "One entry in a List; detail is optional secondary text.",
        is_input: false,
        is_drawing: false,
    },
    ComponentSpec {
        name: "Markdown",
        params: &[req("text")],
        summary: "A block of Markdown text.",
        is_input: false,
        is_drawing: false,
    },
    ComponentSpec {
        name: "Quote",
        params: &[req("text"), opt("source")],
        summary: "A highlighted quotation of Markdown text with an optional source line.",
        is_input: false,
        is_drawing: false,
    },
    ComponentSpec {
        name: "Code",
        params: &[req("code"), opt("language")],
        summary: "A code block with a copy button.",
        is_input: false,
        is_drawing: false,
    },
    // Inputs
    ComponentSpec {
        name: "Button",
        params: &[
            req("label"),
            req("action"),
            choice("variant", true, BUTTON_VARIANTS),
            opt("disabled"),
            opt("icon"),
        ],
        summary: "A button that runs an action.",
        is_input: false,
        is_drawing: false,
    },
    ComponentSpec {
        name: "Pressable",
        params: &[req("children"), req("action")],
        summary: "Makes text or a card clickable; runs an action.",
        is_input: false,
        is_drawing: false,
    },
    ComponentSpec {
        name: "Input",
        params: &[
            req("value"),
            opt("label"),
            choice("type", true, &["text", "number"]),
            opt("placeholder"),
        ],
        summary: "Text or number field; a number field stores numbers, and null when emptied. First argument is a $variable.",
        is_input: true,
        is_drawing: false,
    },
    ComponentSpec {
        name: "TextArea",
        params: &[req("value"), opt("label"), opt("placeholder"), opt("rows")],
        summary: "Multi-line text field; rows is 2 to 20 (default 3). First argument is a $variable.",
        is_input: true,
        is_drawing: false,
    },
    ComponentSpec {
        name: "Select",
        params: &[
            req("value"),
            req("options"),
            opt("label"),
            opt("placeholder"),
        ],
        summary: "Dropdown; options are strings or {value, label}. First argument is a $variable.",
        is_input: true,
        is_drawing: false,
    },
    ComponentSpec {
        name: "SegmentedControl",
        params: &[req("value"), req("options"), opt("block")],
        summary: "2 to 4 short choices in a row. First argument is a $variable.",
        is_input: true,
        is_drawing: false,
    },
    ComponentSpec {
        name: "Slider",
        params: &[
            req("value"),
            req("min"),
            req("max"),
            opt("step"),
            opt("label"),
            opt("unit"),
            opt("marks"),
        ],
        summary: "Shows label and value; unit like \"%\" or \"$\" formats the value. First argument is a $variable.",
        is_input: true,
        is_drawing: false,
    },
    ComponentSpec {
        name: "Switch",
        params: &[req("checked"), req("label")],
        summary: "A liquid-glass toggle switch. First argument is a $variable.",
        is_input: true,
        is_drawing: false,
    },
    ComponentSpec {
        name: "Checkbox",
        params: &[req("checked"), req("label"), opt("lineThrough")],
        summary: "A toggle; lineThrough strikes the label when checked, for to-do lists. First argument is a $variable.",
        is_input: true,
        is_drawing: false,
    },
    ComponentSpec {
        name: "RadioGroup",
        params: &[
            req("value"),
            req("options"),
            opt("label"),
            choice("variant", true, RADIO_VARIANTS),
        ],
        summary: "Mutually exclusive options; options are strings or {value, label, description}. First argument is a $variable.",
        is_input: true,
        is_drawing: false,
    },
    ComponentSpec {
        name: "DatePicker",
        params: &[req("value"), opt("label"), opt("min"), opt("max")],
        summary: "A date field; dates are \"YYYY-MM-DD\". First argument is a $variable.",
        is_input: true,
        is_drawing: false,
    },
    ComponentSpec {
        name: "Form",
        params: &[req("children")],
        summary: "Groups fields; their values go with any @ToAssistant inside.",
        is_input: false,
        is_drawing: false,
    },
    ComponentSpec {
        name: "Timer",
        params: &[req("seconds"), opt("label")],
        summary: "Countdown with start, pause and reset. It counts the bound seconds down to 0. First argument is a $variable.",
        is_input: true,
        is_drawing: false,
    },
    // Media and data
    ComponentSpec {
        name: "Image",
        params: &[
            req("src"),
            req("alt"),
            opt("aspectRatio"),
            choice("radius", true, RADIUS),
            choice("fit", true, &["cover", "contain"]),
        ],
        summary: "Photo from a URL the user or a tool gave; never invent a URL.",
        is_input: false,
        is_drawing: false,
    },
    ComponentSpec {
        name: "Icon",
        params: &[
            req("name"),
            choice("size", true, ICON_SIZES),
            choice("color", true, COLORS),
        ],
        summary: "An icon by name, e.g. \"map-pin\".",
        is_input: false,
        is_drawing: false,
    },
    ComponentSpec {
        name: "Table",
        params: &[req("columns"), req("rows"), opt("caption")],
        summary: "Each row lists its cells in column order; a cell may be a component. Number columns align right.",
        is_input: false,
        is_drawing: false,
    },
    ComponentSpec {
        name: "Chart",
        params: &[
            req("type"),
            req("data"),
            opt("x"),
            opt("series"),
            choice("format", true, &["number", "percent"]),
            opt("stacked"),
            opt("height"),
        ],
        summary: "type is bar, line, area, pie, donut or scatter. data is rows of {x: value}; x is the category key, series the value keys.",
        is_input: false,
        is_drawing: false,
    },
    // Play
    ComponentSpec {
        name: "Flashcard",
        params: &[req("front"), req("back"), opt("hint")],
        summary: "Card that flips between front and back when tapped.",
        is_input: false,
        is_drawing: false,
    },
    ComponentSpec {
        name: "Celebration",
        params: &[req("when")],
        summary: "Bursts confetti when its condition turns true.",
        is_input: false,
        is_drawing: false,
    },
    // Drawing
    ComponentSpec {
        name: "Svg",
        params: &[
            req("children"),
            req("viewBox"),
            opt("label"),
            opt("width"),
            opt("height"),
        ],
        summary: "A drawing for steps, parts, mechanisms, diagrams and layouts. Always give a label.",
        is_input: false,
        is_drawing: false,
    },
    ComponentSpec {
        name: "G",
        params: &[req("children"), opt("transform"), opt("opacity")],
        summary: "Group of shapes; transform like \"rotate(30 50 50)\".",
        is_input: false,
        is_drawing: true,
    },
    ComponentSpec {
        name: "Circle",
        params: &[
            req("cx"),
            req("cy"),
            req("r"),
            choice("fill", true, COLORS),
            choice("stroke", true, COLORS),
            opt("strokeWidth"),
            opt("opacity"),
        ],
        summary: "Circle; fill defaults to the text color, with only a stroke it stays unfilled.",
        is_input: false,
        is_drawing: true,
    },
    ComponentSpec {
        name: "Ellipse",
        params: &[
            req("cx"),
            req("cy"),
            req("rx"),
            req("ry"),
            choice("fill", true, COLORS),
            choice("stroke", true, COLORS),
            opt("strokeWidth"),
            opt("opacity"),
        ],
        summary: "Ellipse; fill defaults to the text color, with only a stroke it stays unfilled.",
        is_input: false,
        is_drawing: true,
    },
    ComponentSpec {
        name: "Rect",
        params: &[
            req("x"),
            req("y"),
            req("width"),
            req("height"),
            choice("fill", true, COLORS),
            choice("stroke", true, COLORS),
            opt("strokeWidth"),
            opt("opacity"),
            opt("rx"),
        ],
        summary: "Rectangle; rx rounds the corners.",
        is_input: false,
        is_drawing: true,
    },
    ComponentSpec {
        name: "Line",
        params: &[
            req("x1"),
            req("y1"),
            req("x2"),
            req("y2"),
            choice("stroke", true, COLORS),
            opt("strokeWidth"),
            opt("opacity"),
        ],
        summary: "Line stroked in the text color, 2 wide, unless stroke and strokeWidth are set.",
        is_input: false,
        is_drawing: true,
    },
    ComponentSpec {
        name: "Path",
        params: &[
            req("d"),
            choice("fill", true, COLORS),
            choice("stroke", true, COLORS),
            opt("strokeWidth"),
            opt("opacity"),
        ],
        summary: "d is SVG path data only (M, L, C, A, Z...). Unfilled unless fill is set.",
        is_input: false,
        is_drawing: true,
    },
    ComponentSpec {
        name: "Polyline",
        params: &[
            req("points"),
            choice("fill", true, COLORS),
            choice("stroke", true, COLORS),
            opt("strokeWidth"),
            opt("opacity"),
        ],
        summary: "Open shape; points like \"0,0 10,5 20,0\".",
        is_input: false,
        is_drawing: true,
    },
    ComponentSpec {
        name: "Polygon",
        params: &[
            req("points"),
            choice("fill", true, COLORS),
            choice("stroke", true, COLORS),
            opt("strokeWidth"),
            opt("opacity"),
        ],
        summary: "Closed shape; points like \"0,0 10,5 20,0\".",
        is_input: false,
        is_drawing: true,
    },
    ComponentSpec {
        name: "SvgText",
        params: &[
            req("text"),
            req("x"),
            req("y"),
            opt("size"),
            choice("fill", true, COLORS),
            choice("anchor", true, TEXT_ANCHORS),
            choice("weight", true, TEXT_WEIGHTS),
        ],
        summary: "A text label at x, y; anchor sets which end sits on x.",
        is_input: false,
        is_drawing: true,
    },
];

/// Action builders usable as expressions.
pub const ACTIONS: &[(&str, &str)] = &[
    ("Set", "@Set($var, value) — sets a $variable"),
    ("Reset", "@Reset() or @Reset($var) — restores defaults"),
    (
        "ToAssistant",
        "@ToAssistant(message) — sends a short first-person message to the assistant",
    ),
    ("OpenUrl", "@OpenUrl(url) — opens an http(s) URL"),
    ("CopyToClipboard", "@CopyToClipboard(text) — copies text"),
];

/// One built-in function.
#[derive(Clone, Copy, Debug)]
pub struct FunctionSpec {
    pub name: &'static str,
    pub min_args: usize,
    pub max_args: usize,
    pub summary: &'static str,
    pub group: &'static str,
}

const fn func(
    name: &'static str,
    min_args: usize,
    max_args: usize,
    group: &'static str,
    summary: &'static str,
) -> FunctionSpec {
    FunctionSpec {
        name,
        min_args,
        max_args,
        summary,
        group,
    }
}

/// Built-in `@functions`. Pure computations; the random ones draw a new value
/// on every evaluation.
pub const FUNCTIONS: &[FunctionSpec] = &[
    // Array & data
    func("Count", 1, 1, "data", "Returns array length"),
    func("First", 1, 1, "data", "Returns first element"),
    func("Last", 1, 1, "data", "Returns last element"),
    func("Sum", 1, 1, "data", "Sum of numeric array"),
    func("Avg", 1, 1, "data", "Average of numeric array"),
    func(
        "Min",
        1,
        9,
        "data",
        "Minimum of numbers or of a numeric array",
    ),
    func(
        "Max",
        1,
        9,
        "data",
        "Maximum of numbers or of a numeric array",
    ),
    func(
        "Sort",
        2,
        3,
        "data",
        "Sort array by field (optional direction \"asc\" or \"desc\")",
    ),
    func(
        "Filter",
        4,
        4,
        "data",
        "Filter array by field, operator (==, !=, >, <, >=, <=, contains), value",
    ),
    func(
        "Round",
        1,
        2,
        "data",
        "Round to N decimal places (default 0)",
    ),
    func("Abs", 1, 1, "data", "Absolute value"),
    func("Floor", 1, 1, "data", "Round down"),
    func("Ceil", 1, 1, "data", "Round up"),
    func(
        "Each",
        3,
        3,
        "data",
        "Evaluate template for each element; arg2 is the loop variable name. Use inline.",
    ),
    func(
        "Append",
        2,
        2,
        "data",
        "Copy of the list with item added at the end",
    ),
    func(
        "Prepend",
        2,
        2,
        "data",
        "Copy of the list with item added at the start",
    ),
    func("Concat", 2, 2, "data", "Joins two lists"),
    func(
        "Remove",
        3,
        3,
        "data",
        "Copy without items whose field equals value; field \"\" compares the items themselves",
    ),
    func(
        "RemoveAt",
        2,
        2,
        "data",
        "Copy without the item at index (0-based; negative counts from the end)",
    ),
    func(
        "Update",
        5,
        5,
        "data",
        "Copy where items whose field equals value get setField set to setValue",
    ),
    func(
        "Toggle",
        2,
        2,
        "data",
        "Adds item if missing, removes it if present",
    ),
    func(
        "Includes",
        2,
        2,
        "data",
        "True if the list has item, or the text contains it",
    ),
    func(
        "Find",
        3,
        3,
        "data",
        "First item whose field equals value, or null",
    ),
    func("IndexOf", 2, 2, "data", "Index of item in the list, or -1"),
    func(
        "Take",
        2,
        2,
        "data",
        "The first n items; a negative n takes the last n",
    ),
    func(
        "Slice",
        2,
        3,
        "data",
        "Items, or characters of text, from start up to end (not included); negative counts from the end",
    ),
    func("Unique", 1, 1, "data", "Distinct items in first-seen order"),
    func("Reverse", 1, 1, "data", "Copy in reverse order"),
    func(
        "Range",
        2,
        3,
        "data",
        "Numbers from start up to end (not included) by step, e.g. @Range(0, 3) is [0, 1, 2]",
    ),
    func(
        "Pick",
        1,
        1,
        "data",
        "A random item, or null for an empty list; call inside @Set",
    ),
    func(
        "Shuffle",
        1,
        1,
        "data",
        "Copy in random order; call inside @Set",
    ),
    func(
        "Flatten",
        1,
        2,
        "data",
        "One list from a list of lists; pass a field name as arg1 for nested list fields",
    ),
    func(
        "Chunk",
        2,
        2,
        "data",
        "The list cut into lists of size items",
    ),
    // Grouping & statistics
    func(
        "GroupBy",
        2,
        2,
        "stats",
        "Group rows by field into [{key, items, count}]",
    ),
    func(
        "Pivot",
        3,
        3,
        "stats",
        "Sum valueField of rows grouped by keyField, one entry per group",
    ),
    func(
        "Top",
        2,
        3,
        "stats",
        "First n rows sorted by field descending (default n 5)",
    ),
    func(
        "Between",
        3,
        4,
        "stats",
        "Rows whose field is between min and max, inclusive",
    ),
    func(
        "Cumulative",
        2,
        2,
        "stats",
        "Running total of field for each row",
    ),
    func(
        "Stats",
        2,
        2,
        "stats",
        "{count, sum, avg, min, max} of a numeric field across rows",
    ),
    // Numbers & text
    func("Pow", 2, 2, "math", "Base to the power of exponent"),
    func("Sin", 1, 1, "math", "Sine of an angle in degrees"),
    func("Cos", 1, 1, "math", "Cosine of an angle in degrees"),
    func("Tan", 1, 1, "math", "Tangent of an angle in degrees"),
    func("Pi", 0, 0, "math", "The constant pi"),
    func("Degrees", 1, 1, "math", "Radians to degrees"),
    func("Radians", 1, 1, "math", "Degrees to radians"),
    func("Sqrt", 1, 1, "math", "Square root"),
    func("Mod", 2, 2, "math", "Remainder"),
    func("Clamp", 3, 3, "math", "Clamp value between min and max"),
    func(
        "Percent",
        2,
        2,
        "math",
        "part / total as a fraction (unrounded; show with @Format(x, \"percent\"))",
    ),
    func(
        "Random",
        0,
        2,
        "math",
        "Random number; no args: 0 to 1, one arg: 0 to n, two args: min to max. Call inside @Set",
    ),
    func(
        "Default",
        2,
        2,
        "text",
        "value unless it is null or empty, else fallback",
    ),
    func(
        "Join",
        2,
        2,
        "text",
        "Join array items with separator; for rows pass \"field\" as separator arg? No: use @Each or a field via @Flatten",
    ),
    func("Split", 2, 2, "text", "Split text by separator"),
    func(
        "Replace",
        3,
        3,
        "text",
        "Replace all occurrences of search with replacement",
    ),
    func("Capitalize", 1, 1, "text", "Uppercase the first letter"),
    func(
        "Plural",
        2,
        3,
        "text",
        "count + singular noun, or plural when count is not 1; optional plural arg",
    ),
    func(
        "Format",
        2,
        2,
        "text",
        "Format a number: \"number\", \"percent\", \"currency\", \"compact\"",
    ),
    func("UpperCase", 1, 1, "text", "Uppercase text"),
    func("LowerCase", 1, 1, "text", "Lowercase text"),
    // Dates
    func("Today", 0, 0, "date", "Today's date as \"YYYY-MM-DD\""),
    func(
        "FormatDate",
        1,
        2,
        "date",
        "Format \"YYYY-MM-DD\"; optional style \"short\", \"long\", \"weekday\", \"month\"",
    ),
    func(
        "AddDays",
        2,
        2,
        "date",
        "Date plus n days as \"YYYY-MM-DD\"",
    ),
    func(
        "AddMonths",
        2,
        2,
        "date",
        "Date plus n months as \"YYYY-MM-DD\"",
    ),
    func(
        "DaysBetween",
        2,
        2,
        "date",
        "Whole days from date a to date b",
    ),
    func(
        "StartOf",
        2,
        2,
        "date",
        "Start of period for a date: \"week\" or \"month\"",
    ),
];

/// Look up a component signature.
#[must_use]
pub fn component(name: &str) -> Option<&'static ComponentSpec> {
    COMPONENTS.iter().find(|spec| spec.name == name)
}

/// Look up a built-in function signature.
#[must_use]
pub fn function(name: &str) -> Option<&'static FunctionSpec> {
    FUNCTIONS.iter().find(|spec| spec.name == name)
}

/// True when `name` is an action builder.
#[must_use]
pub fn is_action(name: &str) -> bool {
    ACTIONS.iter().any(|(action, _)| *action == name)
}
