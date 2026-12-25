//! Reads a player's shader for the game, in a sandbox (`pe_shader::apart`): the text on its input, the answer on its output.

fn main() -> std::io::Result<()> {
    pe_shader::apart::serve(std::io::stdin(), std::io::stdout())
}
