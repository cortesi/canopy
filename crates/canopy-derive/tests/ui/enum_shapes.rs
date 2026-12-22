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

fn main() {}
