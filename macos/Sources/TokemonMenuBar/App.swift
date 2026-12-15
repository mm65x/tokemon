import AppKit
import SwiftUI

enum PreferencesWindow {
    static let id = "preferences"
}

@main
struct TokemonMenuBarApp: App {
    @StateObject private var model = AppModel()

    init() {
        NSApplication.shared.setActivationPolicy(.accessory)
    }

    var body: some Scene {
        MenuBarExtra {
            MenuContentView(model: model)
        } label: {
            MenuBarLabelView(content: model.labelContent)
                .onAppear {
                    model.start()
                }
        }
        .menuBarExtraStyle(.window)

        Window("Tokemon Preferences", id: PreferencesWindow.id) {
            PreferencesView(model: model)
        }
        .windowResizability(.contentSize)
        .defaultPosition(.center)
    }
}
