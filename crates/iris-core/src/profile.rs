/// The desktop assigns a mode before granting a profile or starting services.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileMode {
    Normal,
    Private,
    Safe,
}
