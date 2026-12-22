use canopy::{ViewContext, commands::Callback};
use canopy_derive::derive_commands;

struct App;

#[derive_commands]
impl App {
    #[command]
    fn close(&mut self) {}
}

fn set_on_change(_callback: Callback<String>) {}

fn build(ctx: &dyn ViewContext) {
    set_on_change(App::callback_close(ctx));
}

fn main() {}
