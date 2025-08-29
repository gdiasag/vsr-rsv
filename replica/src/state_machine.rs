pub trait StateMachine {
    fn apply(&mut self, operation: &str) -> String;
}
