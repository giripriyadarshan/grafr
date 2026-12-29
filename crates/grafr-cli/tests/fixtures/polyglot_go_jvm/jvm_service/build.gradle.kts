group = "com.acme.billing"

dependencies {
    implementation("org.springframework.boot:spring-boot-starter-web:3.3.0")
    implementation("org.springframework.boot:spring-boot-starter-data-jpa:3.3.0")
    implementation("org.springframework.kafka:spring-kafka:3.2.0")
    implementation("io.ktor:ktor-server-core:2.3.12")
    implementation("org.jetbrains.exposed:exposed-core:0.50.0")
    testImplementation("org.junit.jupiter:junit-jupiter:5.11.0")
}
