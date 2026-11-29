use clap::Parser;

#[derive(Parser)]
#[command(
    name = "cryptobot",
    version,
    about = "BSC new-pair research and trading bot"
)]
struct Cli {}

fn main() {
    let _cli = Cli::parse();
}
