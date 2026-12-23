use canopy::ScriptEnum;

#[derive(Clone, Copy, PartialEq, ScriptEnum)]
enum Generic<T> {
    One(T),
}

#[derive(Clone, Copy, PartialEq, ScriptEnum)]
enum Empty {}

#[derive(Clone, Copy, PartialEq, ScriptEnum)]
enum Fields {
    One(u32),
}

#[derive(Clone, Copy, PartialEq, ScriptEnum)]
enum Twice {
    Utf8,
    UTF8,
}

#[derive(Clone, Copy, PartialEq, ScriptEnum)]
struct Record {
    value: u32,
}

#[derive(Clone, Copy, PartialEq, ScriptEnum)]
#[script(rename = "Other")]
enum Renamed {
    One,
}

#[derive(Clone, Copy, PartialEq, ScriptEnum)]
#[script(name = "First", name = "Second")]
enum NamedTwice {
    One,
}

#[derive(Clone, Copy, PartialEq, ScriptEnum)]
#[script(name = "two words")]
enum Unnamable {
    One,
}

#[derive(Clone, Copy, PartialEq, ScriptEnum)]
enum Placed {
    #[script(name = "One")]
    One,
}

fn main() {}
