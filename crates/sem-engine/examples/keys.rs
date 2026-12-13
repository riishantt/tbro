fn main() {
    let map = sem_config::Keymap::default_validated();
    let mut actions: Vec<&str> = map.actions();
    actions.sort_unstable();
    for a in actions {
        println!(
            "{}\t{}\t{}",
            map.keys_for(a).join("  "),
            a,
            sem_engine::internal::describe_action(a)
        );
    }
}
