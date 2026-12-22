use canopy::ScriptRecord;

#[derive(ScriptRecord)]
struct Generic<T> {
    value: T,
}

#[derive(ScriptRecord)]
struct Borrowed<'a> {
    value: &'a str,
}

#[derive(ScriptRecord)]
struct Tuple(u32);

#[derive(ScriptRecord)]
struct Unit;

#[derive(ScriptRecord)]
struct Empty {}

#[derive(ScriptRecord)]
enum Choice {
    One,
}

#[derive(ScriptRecord)]
struct Renamed {
    #[script(rename = "other")]
    value: u32,
}

#[derive(ScriptRecord)]
struct Twice {
    #[script(default, default)]
    value: u32,
}

#[derive(ScriptRecord)]
#[script(default)]
struct Whole {
    value: u32,
}

fn main() {}
