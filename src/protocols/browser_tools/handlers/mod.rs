// Handler modules organized by functionality
mod ax;
mod content;
mod form_management;
mod interaction;
mod javascript;
mod navigation;
mod session_management;
mod snapshot;

// Re-export all handler methods are implemented directly on BrowserTools
// via impl blocks in each module, so no need for re-exports here.
// The handlers are accessible through BrowserTools instances.
