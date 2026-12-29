package com.acme.billing

import io.ktor.server.application.Application
import io.ktor.server.routing.get
import io.ktor.server.routing.route
import io.ktor.server.routing.routing
import org.jetbrains.exposed.sql.Table
import org.jetbrains.exposed.sql.selectAll

object LedgerEntriesTable : Table("ledger_entries")

fun Application.configureBillingRoutes() {
    routing {
        route("/api/v1/ktor") {
            get("/ledger/{id}") {
                LedgerEntriesTable.selectAll()
            }
        }
    }
}
