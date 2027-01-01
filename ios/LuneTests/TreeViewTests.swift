import Foundation
import LunePhone
import SwiftUI
import Testing
import UIKit

@testable import Lune

@MainActor
struct TreeViewTests {
    @Test func machineSectionHeaderPreservesHostnameCasing() throws {
        let hostname = "devBox"
        let original = try renderedHeader(hostname, textCase: nil)
        let inSection = try renderedHeader(hostname, textCase: .uppercase)
        let uppercase = try renderedHeader(hostname.uppercased(), textCase: nil)
        let lowercase = try renderedHeader(hostname.lowercased(), textCase: nil)

        #expect(inSection == original)
        #expect(inSection != uppercase)
        #expect(inSection != lowercase)
    }

    private func renderedHeader(_ hostname: String, textCase: Text.Case?) throws -> Data {
        let machine = emptyMachine(hostname, reached: .reached)
        let renderer = ImageRenderer(
            content: MachineSectionHeader(machine: machine).textCase(textCase))
        return try #require(renderer.uiImage?.pngData())
    }
}
