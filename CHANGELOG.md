# Changelog

All notable product changes to Puntovivo are documented here.

---

## [1.26.0](https://github.com/johnny4young/puntovivo/compare/v1.25.0...v1.26.0) (2027-01-02)


### Funcionalidades

* **auth:** port remaining DB-backed auth procedures to native Rust ([b2c85d0](https://github.com/johnny4young/puntovivo/commit/b2c85d0acf94304fc133b0b814b8cc0993da4db4))
* **catalog:** port product variants, bundles, and purchase documents to Rust ([b9dab0c](https://github.com/johnny4young/puntovivo/commit/b9dab0cea3e0122637c021ce5836431577e567d2))
* **core:** port auth setup, telemetry opt-in, quotePromotions and receipt preview to Rust ([75d0512](https://github.com/johnny4young/puntovivo/commit/75d0512ca0e8817a045141f3198b1b936a77b4ec))
* **desktop-rs:** add native tao/wry WebView shell spike embedding pv-trpc ([3d4af5d](https://github.com/johnny4young/puntovivo/commit/3d4af5ddfed35d20b7c719ba3d581ebe5b87fbd0))
* **desktop:** use the data folder and keys of the installed app ([a071463](https://github.com/johnny4young/puntovivo/commit/a0714631125f44b13c48b6448bf8e41b964d770b))
* **dev:** wire dev:rust-stack and Playwright web E2E through pv-trpc ([4fc3d14](https://github.com/johnny4young/puntovivo/commit/4fc3d140db6e20cfa9f7e835b1aa639b53334ec5))
* **employee-shifts:** port schedule, breaks, and attendance sub-routers to Rust ([d1e0a3b](https://github.com/johnny4young/puntovivo/commit/d1e0a3bb9d1eed485ecb22abc06d2742f6000092))
* **inventory:** port count sessions, replenishment suggestions and movement source to Rust ([e8d1d67](https://github.com/johnny4young/puntovivo/commit/e8d1d67f8a8e1c208e4ba63462010f3573e4c546))
* **kds:** port all 10 KDS board and configuration procedures to Rust ([0bea461](https://github.com/johnny4young/puntovivo/commit/0bea461952887721dbd7303cdc71c9dd6fe92f2c))
* **realtime:** add native Rust SSE hub, loopback bridge, and bootstrap reads ([747be45](https://github.com/johnny4young/puntovivo/commit/747be45f7f30b94d470b527d7463ae434ab51193))
* **reports:** port diagnostics, fiscal, accounting, profit and dayClose reports to Rust ([99d2f66](https://github.com/johnny4young/puntovivo/commit/99d2f669c2d15f81463a463ecd9cd88e270c1daf))
* **restaurant:** port openCheck, addRound, modifier BOM deduction and KDS submit to Rust ([8c1fa46](https://github.com/johnny4young/puntovivo/commit/8c1fa464caa973156affe5eaecdef822be44d6f8))
* **restaurant:** port restaurantModifiers procedures to native Rust ([2d46f6c](https://github.com/johnny4young/puntovivo/commit/2d46f6c4358a306498ee59a84846b2e38fb68798))
* **restaurant:** port splitDraft, splitEqual, splitSharedLine and regroupChecks to Rust ([674deca](https://github.com/johnny4young/puntovivo/commit/674deca30faaae29e13cf6c28228043d8b3ed056))
* **restaurant:** port table state, markers, and precheck procedures to Rust ([444be82](https://github.com/johnny4young/puntovivo/commit/444be82e44bf870e0f3e71752d976c2dcb1a4f31))
* **rust:** cerrar al 100% auth, empresas, ventas, recibos, inventario y reportes (75.2%) ([4e89446](https://github.com/johnny4young/puntovivo/commit/4e89446d2a77740e845911209f6c780bba0b2fc8))
* **rust:** completar la IA sin Fastify: PDF, Textract, anomalías, embeddings y salida estricta ([b0c0b75](https://github.com/johnny4young/puntovivo/commit/b0c0b75350bcce41359f1bf5304410b963203b9c))
* **rust:** count invoice PDF pages inside compressed and encrypted objects ([3caa698](https://github.com/johnny4young/puntovivo/commit/3caa698b516ecfd663c2de59e44683cbfc09088d))
* **rust:** create and search product embeddings without Fastify ([657f5b5](https://github.com/johnny4young/puntovivo/commit/657f5b5878f53cbdb426adb7620bb24e83adcfef))
* **rust:** create the database of a new installation without Fastify ([7773911](https://github.com/johnny4young/puntovivo/commit/77739113bd2967e288dcec983e5b6135b29c0f0a))
* **rust:** eliminar fallbacks a Fastify en Ola A (sales_read, peripherals, búsqueda semántica, eventos, conteos, auditoría, retención, privacidad y locale) ([d17eda0](https://github.com/johnny4young/puntovivo/commit/d17eda04a88f11f2b107e894e8cd46913ae8466b))
* **rust:** eliminar fallbacks a Fastify en productos, compras/traslados con lotes/seriales y restaurante (Ola B) ([21d38dd](https://github.com/johnny4young/puntovivo/commit/21d38ddc0f8ffd879e33ab95a5227cd9e3d31482))
* **rust:** eliminate Fastify fallbacks for lot and serial purchases and transfers ([15bd4d0](https://github.com/johnny4young/puntovivo/commit/15bd4d03a68d3c06ed723ed0b1bc5ea35c26dd9b))
* **rust:** eliminate Fastify fallbacks in auditLogs, dataRetention, customer privacy, and tenantLocale ([ec8ae38](https://github.com/johnny4young/puntovivo/commit/ec8ae3890712d8a243ab1c9b3b9f9dcdc606a620))
* **rust:** eliminate Fastify fallbacks in products.create and products.update ([9d1e9f5](https://github.com/johnny4young/puntovivo/commit/9d1e9f56fbf5f913442f37c167410311351d0354))
* **rust:** eliminate Fastify fallbacks in restaurant ordering, precheck, and KDS comandas ([37a52cf](https://github.com/johnny4young/puntovivo/commit/37a52cfd638d491ae3afb3d290c9c8ceda6b121e))
* **rust:** eliminate Fastify fallbacks in sales_read, peripherals, and product semantic search ([72722be](https://github.com/johnny4young/puntovivo/commit/72722be4e3af7df90ed3a266ccd59feba527b57d))
* **rust:** incorporar backend Strangler en Rust con 164 procedimientos nativos y spike WebView ([0a3f351](https://github.com/johnny4young/puntovivo/commit/0a3f351331ab68cad5759aa951db4d53cf7aa90d))
* **rust:** iniciar pv-desktop sin Fastify ni Electron, con datos nuevos o existentes ([0de5065](https://github.com/johnny4young/puntovivo/commit/0de506503e39ba5093f390557f02eb5159e620ed))
* **rust:** keep the installation secrets in the system secure store ([a700855](https://github.com/johnny4young/puntovivo/commit/a700855ce98d7d83eea3e231338a7560411e95ea))
* **rust:** let pv-desktop create the first business ([91ba802](https://github.com/johnny4young/puntovivo/commit/91ba8029ec171d07aaabd7772bc600a01d5ca2bd))
* **rust:** port ai router and native provider clients to Rust ([b44d18c](https://github.com/johnny4young/puntovivo/commit/b44d18c7790207543c9ec75f3a8fe6d4fe3813fa))
* **rust:** port auditLogs and promotions procedures to pv-trpc ([7a724ed](https://github.com/johnny4young/puntovivo/commit/7a724ed3fe0fe91b16485f2887dc0002f35910e1))
* **rust:** port core cash, receivables, day-close, and fiscal reports to pv-trpc ([b1488a9](https://github.com/johnny4young/puntovivo/commit/b1488a9d94c5cbe074f75400d7da544a5236b753))
* **rust:** port employeeShifts, authority, paymentSettings, companion and customer privacy ([a99c2f6](https://github.com/johnny4young/puntovivo/commit/a99c2f6e734345616dee8acf65dc8706862cddc5))
* **rust:** port externalOrders and payments routers to Rust ([25d8a67](https://github.com/johnny4young/puntovivo/commit/25d8a6758ed824ddbe98e5e235b2af58b468b67f))
* **rust:** port fiscal numbering, delivery orders and reservations ([65881ce](https://github.com/johnny4young/puntovivo/commit/65881ce1989a2f051ed8a685a27065ba85e680f6))
* **rust:** port fiscalSettings, upload, and product semantic procedures to Rust ([c805f5c](https://github.com/johnny4young/puntovivo/commit/c805f5c3ee09604c84a575fa550f88d1127f3999))
* **rust:** port inter-site transfers procedures to pv-trpc ([7ba7153](https://github.com/johnny4young/puntovivo/commit/7ba715320dec00db5f7c24e42145121330ace160))
* **rust:** port inventoryLots and inventoryTransformations namespaces ([29c527e](https://github.com/johnny4young/puntovivo/commit/29c527e6695920e55c5bba4962628490b2949ef2))
* **rust:** port launchMigration router to Rust ([59fdc17](https://github.com/johnny4young/puntovivo/commit/59fdc1772100c522ead6472eb1796b0071ef71df))
* **rust:** port operations namespace and isolate verifyChain rate bucket per db ([7e51902](https://github.com/johnny4young/puntovivo/commit/7e51902ee6174dda3c9ae1ed0ff85129452868ea))
* **rust:** port orders and aggregate purchases mutations to pv-trpc ([b93d489](https://github.com/johnny4young/puntovivo/commit/b93d489fa265d9d7431bbbd7a6351c1487f3bad4))
* **rust:** port ownerPush and events routers to Rust ([97d98e5](https://github.com/johnny4young/puntovivo/commit/97d98e5d30761635f39ed0db7732347ba70658b6))
* **rust:** port passwordPolicy, registerZones, loyalty, customerCatalogs, and geography ([3c7d45c](https://github.com/johnny4young/puntovivo/commit/3c7d45c9077ee34d5199e584fe7e1677edc4ee03))
* **rust:** port peripherals router to Rust ([b06a833](https://github.com/johnny4young/puntovivo/commit/b06a83313b500bf651147ffa498498629ae7174b))
* **rust:** port pharmacy router to Rust ([1abe585](https://github.com/johnny4young/puntovivo/commit/1abe5850712f74b9f2462fa50c337c6b6ea07bf1))
* **rust:** port purchase return, void and provider payables to pv-trpc ([75495f7](https://github.com/johnny4young/puntovivo/commit/75495f79d0e17c8608d1332e93daab343616ca81))
* **rust:** port quotations and customer ledger procedures to pv-trpc ([3d0c4f3](https://github.com/johnny4young/puntovivo/commit/3d0c4f34761f91871385575467be6550711cc06a))
* **rust:** port registerIncidents, lossPrevention, and receiptTemplates ([4e81e6c](https://github.com/johnny4young/puntovivo/commit/4e81e6c3c403d63a4e801d895b5d0ecaf7c8d80d))
* **rust:** port remaining cashSessions pace, dayCloseSummary, handoffs, and closing notes ([6ed0443](https://github.com/johnny4young/puntovivo/commit/6ed0443a8cb1ed76cfccc76d6875dd95496fda37))
* **rust:** port restaurantTables, productSerials, transferDestinations and dataRetention ([1ea4b42](https://github.com/johnny4young/puntovivo/commit/1ea4b4200c4cc50469ab8d6d2184fb4ac353d229))
* **rust:** port setupReadiness and managerApprovals procedures ([172dd54](https://github.com/johnny4young/puntovivo/commit/172dd5484b0db49642364a98499059d42184017a))
* **rust:** port shell, settings, logos, observability and provider assignments ([9e19a36](https://github.com/johnny4young/puntovivo/commit/9e19a3634a35b83bb62533c5bf270aea09f0200c))
* **rust:** port sync router to Rust ([35996ee](https://github.com/johnny4young/puntovivo/commit/35996ee967955276d0050ff5b8b5d2497475f846))
* **rust:** port users, quickKeys, settings, companies, locale, and modules writes to pv-trpc ([0fb4aeb](https://github.com/johnny4young/puntovivo/commit/0fb4aeb52d429031b6bdf105975bba05f87b6177))
* **rust:** port vatRates, units, locations, sites, and sequentials to pv-trpc ([6916797](https://github.com/johnny4young/puntovivo/commit/691679787efcba4048226ba362e6e1615a4c897b))
* **rust:** port Wave 4 dashboard and inventory reads to native pv-trpc ([d4e39cd](https://github.com/johnny4young/puntovivo/commit/d4e39cd57e41b426d46ac9adf906a17fc7c900b9))
* **rust:** port Wave 5 inventory entries and stock mutations to pv-trpc ([a582c09](https://github.com/johnny4young/puntovivo/commit/a582c09a6b68c07f37befbe0bec00d056cb8d614))
* **rust:** port Wave 6 providers CRUD and purchases/orders reads to pv-trpc ([55a6e99](https://github.com/johnny4young/puntovivo/commit/55a6e999dac457f896fcada316c092356026bf1d))
* **rust:** port workforce.payroll router to Rust ([5467233](https://github.com/johnny4young/puntovivo/commit/54672333a7a16b921b6efeef58ef9bc550a1a3c8))
* **rust:** portar apertura de cuentas, rondas, división y reagrupación de restaurante al 100% ([ee22350](https://github.com/johnny4young/puntovivo/commit/ee2235074c7ef9cdca55d61c3f60ae52b9a12578))
* **rust:** portar auth, variantes, documentos de compra, turnos y workforce operativo ([3e8914a](https://github.com/johnny4young/puntovivo/commit/3e8914acd955e262a882eb0ac3d02b41d2be1aac))
* **rust:** portar caja, borradores y devoluciones de ventas, y operación POS ([d0bf6ff](https://github.com/johnny4young/puntovivo/commit/d0bf6ffa6d2fe993a970345f1f3c8e3c6b415e19))
* **rust:** portar configuración POS, catálogos, controles de caja y aprobaciones de supervisor ([422b570](https://github.com/johnny4young/puntovivo/commit/422b5709f2d7e4b6291bd6d3414caba7eaedc18d))
* **rust:** portar launchMigration y ai a Rust alcanzando 100% de cobertura tRPC (642/642) ([ba374d4](https://github.com/johnny4young/puntovivo/commit/ba374d40705dbf9e15c71bd431480b61a4f78107))
* **rust:** portar lotes, transformaciones, operaciones, autoridad y privacidad de clientes ([8b52587](https://github.com/johnny4young/puntovivo/commit/8b52587e17d2913ab90274afc927b7be09f78682))
* **rust:** portar modificadores de restaurante, KDS completo, precuenta/estado de mesa y cambio de mesa ([43886d3](https://github.com/johnny4young/puntovivo/commit/43886d39e122429d49d02bfced082f27ebd99320))
* **rust:** portar peripherals, sync, events, ownerPush, fiscalSettings, upload, semantic, payroll, payments, externalOrders y pharmacy a Rust (613/642) ([3c9cd28](https://github.com/johnny4young/puntovivo/commit/3c9cd28c27b42dd388e39c8ff6c92cf40001ac0a))
* **rust:** publish public events natively and handle controlled inventory counts in Rust ([8e3cffb](https://github.com/johnny4young/puntovivo/commit/8e3cffba3fbda9df0a3e63628f783810444ce20f))
* **rust:** resolve Textract credentials like the AWS SDK default chain ([c100213](https://github.com/johnny4young/puntovivo/commit/c100213447b17d1b24db0dd4ebfc80b235422d93))
* **rust:** send strict structured output schemas to OpenAI ([867c603](https://github.com/johnny4young/puntovivo/commit/867c6030be130f90b22be8e679575d64d4f022eb))
* **rust:** upgrade an existing database at startup without Fastify ([5bb04bd](https://github.com/johnny4young/puntovivo/commit/5bb04bd0cfb7ddf7db6e76f5aac5bbd80a8bb72e))
* **sales:** port draft lifecycle, reprint, and returnable-today procedures to rust ([ac82ace](https://github.com/johnny4young/puntovivo/commit/ac82ace1f4941ac7fbc84fb46a7e96f13dcea616))
* **sales:** port retail discardDraft and completeDraft fast paths to rust ([7020219](https://github.com/johnny4young/puntovivo/commit/702021999698dbdd79a41e7972c36a26b43f8539))
* **sales:** port retail previewReturn and returnSale engines to rust ([1702482](https://github.com/johnny4young/puntovivo/commit/170248293bc527a0a975795bd6ac90a0b8675f82))
* **sales:** port sales.changeTable with restaurant service and KDS relocation to Rust ([bacff93](https://github.com/johnny4young/puntovivo/commit/bacff930ef0fa64e0a281183221e2d8d1eb3d3d4))
* **server-rs:** add command envelope, idempotency, and wave 2b mutations ([d701c56](https://github.com/johnny4young/puntovivo/commit/d701c568b1ba9bbc2ff880436dd919d0f3826a74))
* **server-rs:** add wave 2a foundations, locale, cash-session and catalog reads ([c120e86](https://github.com/johnny4young/puntovivo/commit/c120e863e5c63239762d75e68b1ee71bea58da74))
* **server-rs:** port cash session lifecycle, product reads, barcode lookup, and customer reads ([08f0ce5](https://github.com/johnny4young/puntovivo/commit/08f0ce5eb763e8836e4e5351da70dd3e48994989))
* **server-rs:** port customers create/update, quickKeys.list, and cashCloseSettings.get ([6226567](https://github.com/johnny4young/puntovivo/commit/6226567dab831021458eeb397a5f348ec45205f5))
* **server-rs:** port products create, update, and delete fast paths ([5426cc9](https://github.com/johnny4young/puntovivo/commit/5426cc9e58b733fc0f5fea4dfa26fe2f00317b0e))
* **server-rs:** port retail POS sales.create fast path with Strangler fallback ([f7b5439](https://github.com/johnny4young/puntovivo/commit/f7b54391cba03fe2c5f9cbb513052482439d081e))
* **server-rs:** port retail POS sales.void fast path with SSE retraction ([4f83caa](https://github.com/johnny4young/puntovivo/commit/4f83caa7cdfe8551350e39badde4444fb8fa87c7))
* **server-rs:** port sales reads and catalog reference lists ([b818695](https://github.com/johnny4young/puntovivo/commit/b818695ce941f61a0699505e43135bc4e54a46bf))
* **server-rs:** port sales.getById hydrated sale reader with draft privacy ([e1d2a95](https://github.com/johnny4young/puntovivo/commit/e1d2a95d98f04ef5775469f45f67d5e8f19b57d5))
* **server-rs:** port wave 3 companies, providers, discount settings, and sales draft/update procedures ([6febe74](https://github.com/johnny4young/puntovivo/commit/6febe7471a58bd56c5972e00252cef2d844710f9))
* **server-rs:** scaffold puntovivo-rs workspace and port wave 1 ([59369f9](https://github.com/johnny4young/puntovivo/commit/59369f97d7b4e5dd5a26e1007a7dfb5b4bf145bf))
* **workforce:** port employment contracts, time-off, and availability to Rust ([f0b21b1](https://github.com/johnny4young/puntovivo/commit/f0b21b180a0f88405109331fb59f2cfc566964a2))
* **workforce:** port shift swaps and recurring schedule plans to Rust ([05e1f55](https://github.com/johnny4young/puntovivo/commit/05e1f550d8823a118f0d98b0e4122c6a0b59edc7))


### Correcciones

* **audit:** hash audit numbers and text exactly as JavaScript wrote them ([508da70](https://github.com/johnny4young/puntovivo/commit/508da702778b5225c11573fff9f789f729cf6209))
* **auth:** isolate rate limit buckets per procedure ([c734e0d](https://github.com/johnny4young/puntovivo/commit/c734e0de07d562fde9237c4f32d0e589e6b77d32))
* **auth:** key registration and refresh limits by full address ([c80195d](https://github.com/johnny4young/puntovivo/commit/c80195d01e7560b6de24def918bc02a7b2e8e0e0))
* **core:** align lot event insert schema and hybrid proxy handoff ([4454b6f](https://github.com/johnny4young/puntovivo/commit/4454b6f1511fb68d70ad7b9aa7d22764df35a6de))
* **customers:** erase personal data from copies with a cut emoji ([9ff2ff6](https://github.com/johnny4young/puntovivo/commit/9ff2ff698b1afa31a9b99a90929e6314ce8dea15))
* **deps:** raise js-yaml and glob security floors ([b1247fb](https://github.com/johnny4young/puntovivo/commit/b1247fbe8801b18ca0541cbb298e829ed859771d))
* **deps:** raise the minimatch and tar security floors ([c322684](https://github.com/johnny4young/puntovivo/commit/c322684f6027a19a036f3a0feee72cf6a4d66dcc))
* **deps:** subir los pisos de seguridad de js-yaml y glob ([7bd5a95](https://github.com/johnny4young/puntovivo/commit/7bd5a958bdd504a1b8997415086e7093e562c674))
* **deps:** subir los pisos de seguridad de minimatch y tar ([c07a21d](https://github.com/johnny4young/puntovivo/commit/c07a21dd894c70f58f820491fd7d0ac631da522e))
* **desktop:** change an old audit state only after the upgrade ([a91a03a](https://github.com/johnny4young/puntovivo/commit/a91a03af06de40029f38db4a9c84b1bfe4ab52c4))
* **desktop:** keep setup reply ids unique across page loads ([c558cc1](https://github.com/johnny4young/puntovivo/commit/c558cc184b9e5d709869eb893d187a3755feca97))
* **desktop:** open every existing installation with the right audit secret ([0439ce1](https://github.com/johnny4young/puntovivo/commit/0439ce1b44e50480d180ed48e70bd06805f31e45))
* **desktop:** prevent Windows console flash, hidden launch and localhost origin mismatch ([bbd12ed](https://github.com/johnny4young/puntovivo/commit/bbd12ed5d28ade0758f816ee8b30ccb974042142))
* **desktop:** refuse to start when Fastify upstream is the shell itself ([dee1d1e](https://github.com/johnny4young/puntovivo/commit/dee1d1e0b8bed27efc44e905d19a53da5a86c8fc))
* **desktop:** refuse to start when port 8090 is taken and say why ([d561fab](https://github.com/johnny4young/puntovivo/commit/d561fabaf4012436d3f1a62d7e4940285575eef8))
* **events:** never fail a business write because of its webhook event ([6cfe137](https://github.com/johnny4young/puntovivo/commit/6cfe137ceafd0d0c514643f43e643b64c76f1db8))
* **inventory:** keep paired terminals off recipes of other sites ([4c4bd22](https://github.com/johnny4young/puntovivo/commit/4c4bd22d3af1dce12c9914f60ff0d80829a9d336))
* **labor:** resolve midnight DST spring-forward day starts in overtime and attendance ([67dee83](https://github.com/johnny4young/puntovivo/commit/67dee8368068c4fb3dca7cba4ee31a88c6ceb728))
* **receipts:** print the evidence rows the TypeScript renderer prints ([86f1476](https://github.com/johnny4young/puntovivo/commit/86f147698d2c97055ee49c17891f9b0aaaebc2f3))
* **receipts:** wrap thermal receipt lines by word ([9d81fce](https://github.com/johnny4young/puntovivo/commit/9d81fcefaee1823d6a6a9d3960b8ae6ae11513f2))
* **restaurant:** handle nullable restaurant_tables.seat_count in table state projection ([0d98822](https://github.com/johnny4young/puntovivo/commit/0d98822bf6f0b8a1ef633e800fb1f971144b17dd))
* **rust:** accept the time zones Intl accepts at checkout ([c8a9210](https://github.com/johnny4young/puntovivo/commit/c8a921022be9599bf64cd9011da0d218b15e9390))
* **rust:** address review findings across auth, sales, receipts, inventory and reports ([fbdd5b7](https://github.com/johnny4young/puntovivo/commit/fbdd5b74b13270ae784e4cd3d4bbfe28fba5495a))
* **rust:** address wave a fallback review and ci findings ([65add94](https://github.com/johnny4young/puntovivo/commit/65add946e6a9114897f160309f6cbccd3feeb51e))
* **rust:** address Wave B parity, valuation, TOCTOU, and validation defects ([f03c215](https://github.com/johnny4young/puntovivo/commit/f03c215922f405d464bd17f8ad62947d44b5c202))
* **rust:** answer committed sales and voids from the stored result ([6131607](https://github.com/johnny4young/puntovivo/commit/613160737619a24c497c54e752dd75ab1089a432))
* **rust:** bound the memory a crafted page tree can keep ([bf3a719](https://github.com/johnny4young/puntovivo/commit/bf3a7192c16fd63dcb052fb5fb068cabd981c4dc))
* **rust:** close day-close PDF/TOCTOU, push/fiscal wake-up and QR parity ([48dd96f](https://github.com/johnny4young/puntovivo/commit/48dd96f8d22d07f7ac11e96cbb9bdccd6fe21b09))
* **rust:** close review gaps in ai and launchMigration ([92f1f65](https://github.com/johnny4young/puntovivo/commit/92f1f65981dcf3cb30d30c14423a54bd46848b38))
* **rust:** close the write, auth and edge gaps left against Fastify ([af2f8e6](https://github.com/johnny4young/puntovivo/commit/af2f8e66a289af42a1c6db8d659ef3d0e5db248f))
* **rust:** do not join an AWS credential lookup that already ended ([da7a353](https://github.com/johnny4young/puntovivo/commit/da7a35330f0b22cc0e20612e33fe68e3b18e8b32))
* **rust:** emit PDF 1.3 header and exact EOF trailer in day-close artifact ([d11d3d4](https://github.com/johnny4young/puntovivo/commit/d11d3d41530036f73bd2c5ab4e27111be0673795))
* **rust:** enforce site checks, precheck fallback safety, and KDS validation parity ([2b2db62](https://github.com/johnny4young/puntovivo/commit/2b2db62cce24842fdd6a1a823deca59953ff9f82))
* **rust:** harden approval PIN concurrency, checkout hashing, and paired-site guards ([7d73a25](https://github.com/johnny4young/puntovivo/commit/7d73a25c22797acee6a6e069005455bc23856a79))
* **rust:** harden auth rate limits, catalog parity, and workforce validation ([8206b71](https://github.com/johnny4young/puntovivo/commit/8206b7134dba8e67a697f52578c3edcd9fc3d478))
* **rust:** harden launchMigration and ai parity, safety, and durability ([033126d](https://github.com/johnny4young/puntovivo/commit/033126d6f53361fbf761514cc73cce4dbaac4e50))
* **rust:** harden paired-site, fiscal receipt, payments, external orders, payroll and pharmacy parity ([277397e](https://github.com/johnny4young/puntovivo/commit/277397e6b9b612cee6071fd7c4df539d3706ce08))
* **rust:** harden sales lifecycle, handoff journal, and POS parity ([8a13475](https://github.com/johnny4young/puntovivo/commit/8a134759974df4f3afa729c428225153a18291de))
* **rust:** harden strangler security, parity, and tenant confinement ([3a11f8b](https://github.com/johnny4young/puntovivo/commit/3a11f8b869ad42477291cdfe2f6dc1c5791f6f24))
* **rust:** hold split cash sales to the currency payable unit ([237e06d](https://github.com/johnny4young/puntovivo/commit/237e06db8aac540b2d0774c82db1137c5cb51043))
* **rust:** honor the snoozes of a site in the day close ([ce55f98](https://github.com/johnny4young/puntovivo/commit/ce55f98403b003537f6c1a53426bc783ba51f257))
* **rust:** keep a committed command succeeded when its answer fails ([7c98589](https://github.com/johnny4young/puntovivo/commit/7c98589311a90b170edcb0558d29ec4f04da735a))
* **rust:** keep AWS credentials out of the log and share one TLS setup ([c667a3d](https://github.com/johnny4young/puntovivo/commit/c667a3db90c105cac5b92295edc5a7b9c204b75a))
* **rust:** keep companies.updateTelemetryOptIn forwarded to Fastify ([c2cbc0a](https://github.com/johnny4young/puntovivo/commit/c2cbc0aa555e79cd38750bb093b6062343b68786))
* **rust:** keep product AI calls from blocking or double charging a tenant ([b51c5f6](https://github.com/johnny4young/puntovivo/commit/b51c5f61fc2bd674cdd614e9d56899fefa72f2c5))
* **rust:** keep rejected input out of the journal and align auth limits ([6c38f17](https://github.com/johnny4young/puntovivo/commit/6c38f170318f1c53e31d691b437a6c292a2bd88a))
* **rust:** keep the paid part of a catalog run that stops ([bfe05b9](https://github.com/johnny4young/puntovivo/commit/bfe05b95e85786ca8fe959f2860091acc6251252))
* **rust:** keep tills online under load and settle retried commands ([390cd0d](https://github.com/johnny4young/puntovivo/commit/390cd0d393728531d3ceed2561c7c2fdc4a7017b))
* **rust:** let long structured AI answers finish with a known cost ([2513a35](https://github.com/johnny4young/puntovivo/commit/2513a3527cba28a263175ba5164c272b97ee62e7))
* **rust:** load .env in start-rust-strangler to match Fastify env parity ([8356619](https://github.com/johnny4young/puntovivo/commit/83566197b766ce579879100be0003c3ca9b6f3db))
* **rust:** match Fastify in approvals, incidents and tenant settings ([d72f153](https://github.com/johnny4young/puntovivo/commit/d72f153ca5ccd4b36fd785898234e232d4c685a1))
* **rust:** match Fastify promotion fingerprints and reuse shared helpers ([1317eae](https://github.com/johnny4young/puntovivo/commit/1317eae54ac9a880b562b318567a61d6184d102f))
* **rust:** match the migrated schema and Fastify contracts ([6fb8260](https://github.com/johnny4young/puntovivo/commit/6fb82605610ced21341962c439b183feb1b2101c))
* **rust:** match the TypeScript contract in payroll, pharmacy and lot receipts ([f2392f7](https://github.com/johnny4young/puntovivo/commit/f2392f7e6c5bb2847320f2a57b215665b10a557b))
* **rust:** print money for the resolved locale and match JS rounding ([ff90863](https://github.com/johnny4young/puntovivo/commit/ff90863af264c5d64f10c528ee8daf90830c3c0f))
* **rust:** print restaurant tickets without waiting for the outbox worker ([1bb6424](https://github.com/johnny4young/puntovivo/commit/1bb6424cf219a4662274db2394b77fd7e44e7223))
* **rust:** query approval_evidence column in cash drawer approval claim ([17ad0d8](https://github.com/johnny4young/puntovivo/commit/17ad0d883c4a53089183d3da55a1a9e80bfc0957))
* **rust:** reach AI providers over HTTPS ([e862487](https://github.com/johnny4young/puntovivo/commit/e86248798ed7b64ea311aba04b2c96640244a1ee))
* **rust:** read proxy headers as the trusted hop wrote them ([6bda0b9](https://github.com/johnny4young/puntovivo/commit/6bda0b97a0417fead58165f9a9816cbec8a7fcfe))
* **rust:** read the external order key from the server configuration ([4fc1b18](https://github.com/johnny4young/puntovivo/commit/4fc1b183ff8923fdb21f9a9de3aed29fda970ee3))
* **rust:** replay accepted external orders and log the printer failure ([918d4e5](https://github.com/johnny4young/puntovivo/commit/918d4e54e5e033ec474729a48564515fe8630ae1))
* **rust:** require a site on restaurant orders and report failures like Fastify ([99489cf](https://github.com/johnny4young/puntovivo/commit/99489cf780b16cd6c87786960ba0940bb9271ed1))
* **rust:** reserve and settle budgets for embeddings and parseCartCommand ([86b1b9e](https://github.com/johnny4young/puntovivo/commit/86b1b9e3e210849d272e24d1885c3bc45102fa5f))
* **rust:** resolve one client address behind a reverse proxy ([ade7208](https://github.com/johnny4young/puntovivo/commit/ade720897e9271e1316828711fd8cf7cfa352c49))
* **rust:** restore TypeScript parity in quotes, counts, day close, receipts and setup ([f48cdd2](https://github.com/johnny4young/puntovivo/commit/f48cdd2a9761f1fdf161172744c43836ac1ff653))
* **rust:** scope an anomaly snooze to the site where it was made ([bd81505](https://github.com/johnny4young/puntovivo/commit/bd8150506ecaeae256b9baf1e41281f1fcfbbdf6))
* **rust:** scope paired-site anomalies by transaction ([b274d54](https://github.com/johnny4young/puntovivo/commit/b274d54d34b1b5107ce5452f58b9beca74e3469b))
* **rust:** share one lot expiry rule across search, promotions and lots ([dd7955d](https://github.com/johnny4young/puntovivo/commit/dd7955d3cbab04d004fe14bf0f3b59cdca1053eb))
* **rust:** sort modifier groups like Fastify and align the changeTable audit row ([299eb11](https://github.com/johnny4young/puntovivo/commit/299eb110d609b926b619bfe56c36d760fdcd31e0))
* **rust:** stop client tax overrides on restaurant orders and match Fastify writes ([477da42](https://github.com/johnny4young/puntovivo/commit/477da42877d87413563e9bcf0b1cf4a81f3b7ea3))
* **rust:** stop promising work that only Fastify can finish ([ed1504c](https://github.com/johnny4young/puntovivo/commit/ed1504c700eeff00728022eb0b48d06791401f1f))
* **rust:** tighten parity, paired-site guards, and tests across ported namespaces ([005ac21](https://github.com/johnny4young/puntovivo/commit/005ac2148008636191507845b3010c6dad48c6c0))
* **server:** keep sign-in limits when a release inherits test variables ([da4c340](https://github.com/johnny4young/puntovivo/commit/da4c34023b58c591d62396bbe368398545a3f4af))
* **server:** refuse unsafe databases before the Rust first run ([de91da5](https://github.com/johnny4young/puntovivo/commit/de91da50fd9e2a4ce84a752094ecd99401fee1f3))


### Rendimiento

* **rust:** optimize DbPool lazy growth and single-conn auth context ([643470d](https://github.com/johnny4young/puntovivo/commit/643470d97eda7a75be5b3227a114cbe3edd26cf9))
* **rust:** use chain_hash index hint and cached statement in verify_audit_chain ([ebabe47](https://github.com/johnny4young/puntovivo/commit/ebabe47ec1a994839be4460e27fde1bc33c47c63))
* **server-rs:** enable release thin LTO, symbol stripping, SQLCipher pool tuning, and prepare_cached ([e7c139e](https://github.com/johnny4young/puntovivo/commit/e7c139ec8178bc4635c98c2c7b5feb9708430055))


### Refactorizaciones

* **rust:** reorganize wave modules by business domain ([e46cd03](https://github.com/johnny4young/puntovivo/commit/e46cd038e056cea28d001433b1d868a9a856a482))
* **rust:** settle every ai call through one helper ([0984e2e](https://github.com/johnny4young/puntovivo/commit/0984e2ee40616fbcaab119e895da7afeee4418cb))
* **rust:** share helpers and tighten the native fallback replacements ([66988da](https://github.com/johnny4young/puntovivo/commit/66988dadc86f9ba500680570e84057ce2af8f94c))
* **rust:** share policy, price and DIAN helpers across ported procedures ([2cc74ae](https://github.com/johnny4young/puntovivo/commit/2cc74ae8363fafeab11e1f9c0880cad2d9d0ac69))
* **rust:** share the contract test session and the pharmacy key reader ([7e5a580](https://github.com/johnny4young/puntovivo/commit/7e5a58053e487c0aabd3dd0c8d0a179e4cdb7a8b))

## [1.25.0](https://github.com/johnny4young/puntovivo/compare/v1.24.0...v1.25.0) (2026-12-28)


### Funcionalidades

* **kds:** remember whether a kitchen comanda may be on paper ([4fd4fd8](https://github.com/johnny4young/puntovivo/commit/4fd4fd8c1922a00b2919d9ce1197534e226dc3b2))
* **ui:** add popover, tooltip and menu primitives ([ab5fbdb](https://github.com/johnny4young/puntovivo/commit/ab5fbdb019c9c949c83504c6e1baaca1fbf6aa50))
* **ui:** agregar primitivos de popover, tooltip y menú ([2ea7c2e](https://github.com/johnny4young/puntovivo/commit/2ea7c2edb789bdde20e22c58cb494ffaa9623444))


### Correcciones

* **ai:** harden ollama cloud parser, url check and error unwrapping ([9bba783](https://github.com/johnny4young/puntovivo/commit/9bba7836197f7cfb6ef046cf63b950cc008a87b9))
* **ai:** rechazar modelos cloud de Ollama detrás de loopback ([3c00bdf](https://github.com/johnny4young/puntovivo/commit/3c00bdfafec8dd62d9ca33e6e413974768da53d9))
* **ai:** reemplazar los modelos de texto de OpenAI antes de su retiro ([f13345f](https://github.com/johnny4young/puntovivo/commit/f13345f0fe440c07ae6dd258bc9b807d104142f1))
* **ai:** refuse Ollama cloud models behind loopback ([a142366](https://github.com/johnny4young/puntovivo/commit/a142366b5a92504c8d48f7d7014fb7f1081ab218))
* **ai:** replace the retiring OpenAI chat models and apply retirement dates ([c8e8915](https://github.com/johnny4young/puntovivo/commit/c8e8915ed4061ca096b8f5d1469996647d21b51b))
* **ai:** retry brief Ollama outages and audit refused model checks ([250f4d4](https://github.com/johnny4young/puntovivo/commit/250f4d41bf1c4bb307ea045b5683ccd44094928f))
* **auth:** stop the request lifecycle after a csrf rejection ([3e578e4](https://github.com/johnny4young/puntovivo/commit/3e578e40c904010f12b4ce35e9b50e06f366fe1b))
* **data-import:** accept the prices a product export writes ([372e6ef](https://github.com/johnny4young/puntovivo/commit/372e6efe5e56793def6154bc438cc37ec34b5c91))
* **deps:** retry the network failures pnpm 11.29.1 reports ([96c1baa](https://github.com/johnny4young/puntovivo/commit/96c1baa51947a0cdb5feb1e7fd0b1437a8437040))
* **deps:** update fastify to 5.12.10 ([f2cdbc5](https://github.com/johnny4young/puntovivo/commit/f2cdbc529a922e766279fa69da6098661348df4b))
* **desktop:** keep the 5 s wait before replacing a stuck server worker ([279141a](https://github.com/johnny4young/puntovivo/commit/279141a21cf7f6fd97914a7e7b7e230f984599e3))
* **desktop:** stop passing the sandbox switch to the Electron budget kit ([e510f17](https://github.com/johnny4young/puntovivo/commit/e510f171807d3d4fe99bdbadeb4f6d8b260abd6b))
* **fiscal:** agree on the latest attempt and recover the agreed due date ([6f89235](https://github.com/johnny4young/puntovivo/commit/6f8923512c464f6d1ba1d0f1131ee348343ce06f))
* **fiscal:** date a released document on the day it is signed ([89f6082](https://github.com/johnny4young/puntovivo/commit/89f6082c8b8e5ecc3f50b135f87c618c5f962ab9))
* **fiscal:** declarar el vencimiento acordado en las ventas a crédito ([b589a26](https://github.com/johnny4young/puntovivo/commit/b589a2613a3b011a5d86e5d4e7505ede8de648f7))
* **fiscal:** declare the agreed due date of credit sales ([e2be793](https://github.com/johnny4young/puntovivo/commit/e2be793a93182493dc4d66dcca3ed45979f6e320))
* **fiscal:** drop the unreachable already-sent contingency case ([f1d4b66](https://github.com/johnny4young/puntovivo/commit/f1d4b665352b865259366a382ace407e4912bbff))
* **fiscal:** fechar de nuevo el documento cuando el reloj ya permite firmar ([9369f06](https://github.com/johnny4young/puntovivo/commit/9369f06222353cc09bd0ea9e77efdebe6fa8710b))
* **fiscal:** keep a waiting document's date when the new one is worse ([ffc716a](https://github.com/johnny4young/puntovivo/commit/ffc716a7067d8b9ecf6f3a4d626e58ca85690af4))
* **fiscal:** keep dates consistent when a corrected clock wakes the queues ([4d627c5](https://github.com/johnny4young/puntovivo/commit/4d627c52f4780b503b7e77444487f9014da338c0))
* **fiscal:** keep the credit term when a wrong clock is corrected ([9e208ec](https://github.com/johnny4young/puntovivo/commit/9e208ec146e50ccfa9134335f8bc4aca736e4dd0))
* **fiscal:** leave the receivable alone when a document is restamped ([0e1365f](https://github.com/johnny4young/puntovivo/commit/0e1365f7fc33ef17d8a76ac8f3897887f1d720f3))
* **fiscal:** liberar la prueba del circuito cuando el reloj aplaza el documento ([d50237f](https://github.com/johnny4young/puntovivo/commit/d50237ffdfd6ba21df9452eb93323375c6000c60))
* **fiscal:** re-date a document only when the clock is confirmed ([6910140](https://github.com/johnny4young/puntovivo/commit/6910140daca6d0a35d0e996ef64f97aa8f8a151a))
* **fiscal:** re-date only what was never sent and has a number in force ([b31b7c9](https://github.com/johnny4young/puntovivo/commit/b31b7c9bee2e9651255c300392940d1017cf6875))
* **fiscal:** reanudar la emisión al corregir un reloj adelantado ([d2bb9b1](https://github.com/johnny4young/puntovivo/commit/d2bb9b13d35a2fdc8a935dcdb275c7e9094ffe79))
* **fiscal:** release the circuit probe on every attempt exit ([ad69d07](https://github.com/johnny4young/puntovivo/commit/ad69d071fb7dc86fcc196093eddc436d778d1b59))
* **fiscal:** restamp a clock-blocked document once the gate opens ([3866518](https://github.com/johnny4young/puntovivo/commit/3866518d37058d794e49c5c1aef7b1dcc99858f4))
* **fiscal:** resume queued work after a fast clock is corrected ([42ee7dd](https://github.com/johnny4young/puntovivo/commit/42ee7dde9ab3fedfcfb1ac0051e6b891102ab19e))
* **kds:** keep shared dishes and paper layout on waiting comandas ([394580d](https://github.com/johnny4young/puntovivo/commit/394580d0cccf085b9d7bf8bbdff60f4bc4d1fe53))
* **kds:** no imprimir comandas de platos ya anulados ([d2180fe](https://github.com/johnny4young/puntovivo/commit/d2180fe83badb85d4e4956e507a0c74a45e157ac))
* **kds:** stop counting a returned share as a dish still wanted ([f8e2bea](https://github.com/johnny4young/puntovivo/commit/f8e2bea6cc62121d6c9038b5902d87a1609bb462))
* **kds:** stop printing kitchen comandas after their void ([abef404](https://github.com/johnny4young/puntovivo/commit/abef404ffd321cd3acb89ba5e0c10f28870de57a))
* **kds:** treat a dish as split without links only with proof of the split ([bfdc818](https://github.com/johnny4young/puntovivo/commit/bfdc818091011981814c49354461f805c151b72f))
* **kds:** void a shared dish on paper only when its last share is gone ([aaa70c3](https://github.com/johnny4young/puntovivo/commit/aaa70c34158849570f209b98a25734ff1727a20d))
* **pharmacy:** alert on allergy synonyms and drug families ([33f430b](https://github.com/johnny4young/puntovivo/commit/33f430ba31aa29a30099966ea8b0b32c806eee7b))
* **pharmacy:** avisar alergias por sinónimos y familias de medicamentos ([78a48d8](https://github.com/johnny4young/puntovivo/commit/78a48d8207d2c4b29a72953fa407c28211471b1f))
* **reports:** contabilizar los faltantes y sobrantes de transferencias ([de9d94a](https://github.com/johnny4young/puntovivo/commit/de9d94aef67f0e8a36202a07e8e018a8555b5dc3))
* **reports:** mostrar los productos vendidos a pérdida en Rentabilidad ([77a0246](https://github.com/johnny4young/puntovivo/commit/77a02460396ad92f32037b234cfef558fed92247))
* **reports:** post resolved transfer differences in the accounting export ([b478644](https://github.com/johnny4young/puntovivo/commit/b478644412ab077365f651cd92fda68054c4c7f4))
* **reports:** surface products sold at a loss beyond the profit limit ([99b22a0](https://github.com/johnny4young/puntovivo/commit/99b22a03e3f0c5c4c620d76522a14e16d1476113))
* **reports:** warn when audit retention erased a transfer resolution ([73346d2](https://github.com/johnny4young/puntovivo/commit/73346d21d38814be0b2301c7b6e403d5ee53d424))
* **sales:** carry print doubts across retries of older jobs ([adb3a5d](https://github.com/johnny4young/puntovivo/commit/adb3a5d992851a4ea06865c9ca46c2a2ac7cfe22))
* **sales:** check who can discard before asking for approval ([c0c1f3c](https://github.com/johnny4young/puntovivo/commit/c0c1f3c8735dcd8f5b246e66b1ac83a2b737a507))
* **sales:** exigir aprobación para descartar una cuenta ya preparada ([2a1e9d3](https://github.com/johnny4young/puntovivo/commit/2a1e9d35e0687b8ae239d21ab18fa84c9212a626))
* **sales:** keep evidence of possible prints and approved reasons ([98464ef](https://github.com/johnny4young/puntovivo/commit/98464ef5c3211f8f9d1bdea94c2db580ecb8490f))
* **sales:** require approval to discard prepared drafts ([578bdaa](https://github.com/johnny4young/puntovivo/commit/578bdaa636d90c0c393a08205b10ef865f868732))
* **security:** exigir Node.js 26.15.1 y avisar cuando no se cumple ([ced4cbe](https://github.com/johnny4young/puntovivo/commit/ced4cbec3d7e1ef71bead6506002f21596fa0392))
* **security:** require Node.js 26.15.1 ([5869e68](https://github.com/johnny4young/puntovivo/commit/5869e68d31f41621b45c141421f376a7db0e7592))
* **server:** actualizar fastify a 5.12.10 y detener la petición tras un rechazo CSRF ([a46931e](https://github.com/johnny4young/puntovivo/commit/a46931e972c09967d11c59c35d646dbf88470fe3))
* **sync:** finish long drains and keep settled rows out of the way ([c06ce70](https://github.com/johnny4young/puntovivo/commit/c06ce705b6830f8455d23e7249885503a8ef32e6))
* **sync:** hide the offline retry when every queued row failed for good ([4ef38bd](https://github.com/johnny4young/puntovivo/commit/4ef38bd3ebfbbe44ec396d60efc3f3997f993ec1))
* **sync:** procesa la cola del escritorio con el mismo servicio y cierra las filas no soportadas ([3a0b6df](https://github.com/johnny4young/puntovivo/commit/3a0b6dfbcb304a8887e8cc0fbab3a2bb112c8e0e))
* **sync:** share outbox processing and settle unsupported rows ([6ce3277](https://github.com/johnny4young/puntovivo/commit/6ce3277149716cc44d020f02712bc89992142169))
* **sync:** stop a desktop drain when its session or server changes ([be76075](https://github.com/johnny4young/puntovivo/commit/be7607500baf633a9fd3cef5cd564cf4268b24c8))
* **tables:** abrir los menús de la barra desde el borde izquierdo del botón ([4119f27](https://github.com/johnny4young/puntovivo/commit/4119f276aa92a1207e46827b247b9a1ac39824f4))
* **tables:** open toolbar menus from the left edge of their button ([9ff2702](https://github.com/johnny4young/puntovivo/commit/9ff27025a76cbc2e9948bcfebb3a928be26cd03a))
* **ui:** keep closed selects and hovered buttons still ([1c3fdb3](https://github.com/johnny4young/puntovivo/commit/1c3fdb3745b64eae4bca6a6ab3eb22d05be10261))
* **ui:** name collapsed links and keep typing from committing a select ([25e7d74](https://github.com/johnny4young/puntovivo/commit/25e7d744eb4c7af3e38ffc4a3002724129807328))
* **web:** label exported sale and quotation taxes neutrally ([a67024b](https://github.com/johnny4young/puntovivo/commit/a67024b590bd1d509a40b259229506ad52639dbd))
* **web:** localizar columnas de exportación de tablas y pluralizar resumen de rentabilidad ([79102bb](https://github.com/johnny4young/puntovivo/commit/79102bb96df6bff044e063a49fb9cc2fbdd0ba40))
* **web:** localize table export columns and pluralize profitability summary ([039a549](https://github.com/johnny4young/puntovivo/commit/039a549dff9a5ee82f37568606383809b3263f76))


### Rendimiento

* **kds:** look up old split checks by id when voiding a dish ([36ce6a5](https://github.com/johnny4young/puntovivo/commit/36ce6a5289d167d91ddffead730dadce95625670))
* **reports:** load the accounting export copy in its own namespace ([44b3b1e](https://github.com/johnny4young/puntovivo/commit/44b3b1ee67d0b3fdfb5cec0f50a7c7d3855b8948))
* **web:** drop two unused startup translations ([7755afa](https://github.com/johnny4young/puntovivo/commit/7755afac3722a7f5cc45d5b3b07ebf6a023973f5))


### Refactorizaciones

* **ai:** simplify the Ollama local-only guard and its tests ([53dbca2](https://github.com/johnny4young/puntovivo/commit/53dbca2284a1e5cee18e6a385c1c4ba355ffced3))
* **fiscal:** resolve the declared due date on read ([8b135d3](https://github.com/johnny4young/puntovivo/commit/8b135d3c4bd42afa6b14ffc92e5daf7d57aee45f))
* **fiscal:** simplify the restamp condition and trim its tests ([89f8fb9](https://github.com/johnny4young/puntovivo/commit/89f8fb9ae83e338b30256517870c51fbc9a36c17))

## [1.24.0](https://github.com/johnny4young/puntovivo/compare/v1.23.0...v1.24.0) (2026-12-23)


### Funcionalidades

* **fiscal:** detect DIAN clock skew before signing and surface diagnostics ([f7efb5e](https://github.com/johnny4young/puntovivo/commit/f7efb5e35bd055dfcf6fb9f4e79d30b0fd463ccf)), refs [#681](https://github.com/johnny4young/puntovivo/issues/681)
* **fiscal:** detectar desfase de reloj DIAN antes de firmar y mostrar diagnóstico ([f03a6b6](https://github.com/johnny4young/puntovivo/commit/f03a6b67854dd94d8a494644d327bc6ccfbd9c3c))
* **fiscal:** etiquetar CUFE/CUDE en el modal XML desde la etiqueta derivada ([243325f](https://github.com/johnny4young/puntovivo/commit/243325fd52cab46073cba600b5bf55f726df5561))
* **fiscal:** persist hash_kind and label CUFE/CUDE across projections and XML modal ([7259013](https://github.com/johnny4young/puntovivo/commit/725901373bce8fcdcfa3b07f786ad3b9636e6678)), refs [#696](https://github.com/johnny4young/puntovivo/issues/696)
* **fiscal:** resume clock-skew intents automatically with the current time ([3c17eac](https://github.com/johnny4young/puntovivo/commit/3c17eac05a6e69119ce178554458aa618ba81e33))
* **inventory:** abrir documento origen desde movimientos y ajustar costo auditado en lotes sin consumo ([fa0a9b6](https://github.com/johnny4young/puntovivo/commit/fa0a9b6b29e012818c56484e453fb296ffe51129))
* **inventory:** correct an untouched lot by its exact total ([9235ea6](https://github.com/johnny4young/puntovivo/commit/9235ea65550411df313ebe80dbb12967df87c71b))
* **inventory:** open movement source document and audit untouched lot cost adjustments ([2863585](https://github.com/johnny4young/puntovivo/commit/28635853d8373394c8d511422a493b0d63e268cb))
* **sales:** add optional post-seal cashier closing note on drawer discrepancies ([f103bc1](https://github.com/johnny4young/puntovivo/commit/f103bc1b27f9026100ab1268021f6e883e6e3d7f))
* **sales:** agregar nota contextual opcional del cajero tras sellar cierre ciego con diferencia ([667b33a](https://github.com/johnny4young/puntovivo/commit/667b33a9723eb3608c4f00c181a8a844b7c0118c))


### Correcciones

* **desktop:** conservar el puente IPC al volver a la app desde el companion ([6587b2a](https://github.com/johnny4young/puntovivo/commit/6587b2adc1353795e36acfd281b29b236402188d))
* **desktop:** corregir el smoke empaquetado en Windows y Linux y cerrar el bypass de límites ([e00e58a](https://github.com/johnny4young/puntovivo/commit/e00e58a8070a6d81e43a1d0765d0c02fcb77107f))
* **desktop:** extract the previous Electron with Windows tar in the safeStorage proof ([7c84eef](https://github.com/johnny4young/puntovivo/commit/7c84eef18137955fefdf330bbc7ea175ec210360))
* **desktop:** restringir el modo E2E a builds de prueba en compilación ([6d71249](https://github.com/johnny4young/puntovivo/commit/6d7124970df86d2a1e244e742245042455c92e4a))
* **desktop:** restringir el modo E2E a builds de prueba en compilación ([eb352fd](https://github.com/johnny4young/puntovivo/commit/eb352fdf9143298c3e72d1d09fe94f94b2eddb5d)), refs [#678](https://github.com/johnny4young/puntovivo/issues/678)
* **desktop:** validar remitente y origen en todos los canales IPC ([1ac0481](https://github.com/johnny4young/puntovivo/commit/1ac0481153d0ee8faf67ca9d83141c60b4a5fe96))
* **fiscal:** check contingency numbers and judge issued numbers by stored documents ([15ed8bc](https://github.com/johnny4young/puntovivo/commit/15ed8bcb017d0fb9d7d652fa99212dfc5bc7e412))
* **fiscal:** keep clock-skew retries safe and resumable ([e72bff0](https://github.com/johnny4young/puntovivo/commit/e72bff0dd5fc260ccae19e87965ed9cad00a35d4))
* **fiscal:** keep the clock-skew resume probe off DIAN outages ([13cda19](https://github.com/johnny4young/puntovivo/commit/13cda1946e613863a6dfcdef1705d394f8cf333d))
* **fiscal:** refuse a consecutive outside the unissued part of the range ([a8b035f](https://github.com/johnny4young/puntovivo/commit/a8b035f18bcc05d0c7f280b9567b5c9ff8015f9e))
* **fiscal:** refuse contingency ranges the registry already numbers ([1a6e8d8](https://github.com/johnny4young/puntovivo/commit/1a6e8d86088202290a85beafac8a17c06818ee8c))
* **fiscal:** refuse document numbers two numbering prefixes can share ([11fa55a](https://github.com/johnny4young/puntovivo/commit/11fa55a1142785d1d92ff13560114eb522a5121b))
* **fiscal:** share the clock skew evaluator and stop blocking idle tills ([8f4bc87](https://github.com/johnny4young/puntovivo/commit/8f4bc872e708fe21dfc4afdc09eb17c23bb53597))
* **fiscal:** skip numbers other documents already carry ([c9d05f3](https://github.com/johnny4young/puntovivo/commit/c9d05f311f2758f627c23837ec0bb66abb499de5))
* **inventory:** keep lot cost corrections exact and current ([c5e7d7e](https://github.com/johnny4young/puntovivo/commit/c5e7d7ea3c61bdeeb9aef44ea49c473b8bcd7cb9))
* **inventory:** retry a lot cost correction against the live lot ([8c9ab11](https://github.com/johnny4young/puntovivo/commit/8c9ab1180832ce15a8269bed5924c4525b1a57e6))
* **sales:** corregir contraste y tema en el resumen de cierre de caja ([b353932](https://github.com/johnny4young/puntovivo/commit/b35393216c6598222ee09c4467f5bc253f11cd0e))
* **sales:** keep cashier notes legible in signed evidence and safe while typing ([325efd3](https://github.com/johnny4young/puntovivo/commit/325efd3faacc7f8f6fa588c021a79259ba94d61f))
* **sales:** keep day-close summary and pulse card readable across themes ([53a2deb](https://github.com/johnny4young/puntovivo/commit/53a2deb91be326e80b9f0948f3f3b7db7b4e99c3))
* **security:** drop the plist audit disposition ([f383835](https://github.com/johnny4young/puntovivo/commit/f3838356f1c207b2829cd000dea7471a6925f258))
* **security:** retirar la excepción de auditoría de plist ([402c2f9](https://github.com/johnny4young/puntovivo/commit/402c2f95d0fdd8dbbb7387b65c2fe872db117629))


### Refactorizaciones

* **desktop:** centralizar la bandera de build E2E y su escaneo ([1bd667f](https://github.com/johnny4young/puntovivo/commit/1bd667f30e12fe204b7ba17e1f1138f1bca01b96))
* **desktop:** unificar los tipos de confianza IPC y documentar handleTrusted ([11d5551](https://github.com/johnny4young/puntovivo/commit/11d55510a9334c3d33b132840009d638413f55ac))
* **fiscal:** centralizar la asignación de consecutivos y retirar la ruta legacy de emisión ([2344196](https://github.com/johnny4young/puntovivo/commit/2344196315585044711777c352d17f2e30391caa))
* **fiscal:** centralize consecutive allocation and retire legacy emit path ([6603760](https://github.com/johnny4young/puntovivo/commit/66037609128ad46d98cf272552484ddfcab4bc9d)), refs [#667](https://github.com/johnny4young/puntovivo/issues/667)
* **fiscal:** label the XML modal identifier from the derived DIAN name ([96982ff](https://github.com/johnny4young/puntovivo/commit/96982ffd4f59b28bb7219b532c37f14e059ce16d))
* **inventory:** derive lot consumption from the received quantity ([40089fc](https://github.com/johnny4young/puntovivo/commit/40089fca7bf246e40648e38c5bdfae7db71245ea))
* **inventory:** import the transfer details modal statically in the movement drawer ([f4e93ed](https://github.com/johnny4young/puntovivo/commit/f4e93ed033d80dec59fedd3c52bca1b6e2c8d541))
* **inventory:** simplify the movement source and lot cost contracts ([067dd5a](https://github.com/johnny4young/puntovivo/commit/067dd5a8f2c77e9fcf3fd6d142c84ffcd89d26b9))
* **sales:** drop the unreachable cashier note sign-off guard ([eeae317](https://github.com/johnny4young/puntovivo/commit/eeae317317a112035781bb47caaab7ef14cce02b))

## [1.23.0](https://github.com/johnny4young/puntovivo/compare/v1.22.1...v1.23.0) (2026-12-19)


### Funcionalidades

* **customers:** set a credit term per customer and harden receivables aging ([9d12a94](https://github.com/johnny4young/puntovivo/commit/9d12a946d377d3945985c605ca419821e4ebf9cb))
* **dashboard:** add actionable overdue receivables block to Today and Owner Companion ([5f378c1](https://github.com/johnny4young/puntovivo/commit/5f378c12a8fcec2d45a2f220ef856b6cb185b5e7))
* **dashboard:** agregar bloque accionable de cartera vencida en Hoy y Owner Companion ([4ce558f](https://github.com/johnny4young/puntovivo/commit/4ce558f82a3909f3b8b34b2dc0360e08f7117979))
* **fiscal:** parameterize Colombia annual UVT schedule and add 2027 provisional entry ([0224e22](https://github.com/johnny4young/puntovivo/commit/0224e226ce44e2393f9896ac1b7d2b7b578ba3d9))
* **payments:** resolve transfer tenders stuck in needs_reconciliation ([e7d2b2f](https://github.com/johnny4young/puntovivo/commit/e7d2b2f010df68088e91a5eb445bd5567976449f))
* **payments:** resolver pagos por transferencia en estado needs_reconciliation ([454418b](https://github.com/johnny4young/puntovivo/commit/454418b394ebd96e351d863ac95716ae06dd19b7))
* **reports:** advertir transferencias pendientes al cierre del día e incluirlas en el PDF ([be97ce9](https://github.com/johnny4young/puntovivo/commit/be97ce97f951c9973b7f8490b0a717d5b418fb2a))
* **reports:** mostrar mermas y vencimientos valorados como bloque operativo en rentabilidad ([6c89230](https://github.com/johnny4young/puntovivo/commit/6c892309df470adab26c77be597e4c8b91d99d60))
* **reports:** show valued inventory shrinkage and expiry block on profitability ([5105e95](https://github.com/johnny4young/puntovivo/commit/5105e95619e51d7741ae4bd82413a87ab5f54905))
* **reports:** warn on unresolved transfers at day close and print them in PDF ([0665d17](https://github.com/johnny4young/puntovivo/commit/0665d17b19ce9c01b3a7fec45080deeb60c68308))
* **website:** add Colombia pilot waitlist form and build-time RSS feed ([75dddd7](https://github.com/johnny4young/puntovivo/commit/75dddd77409ca1185b8680ec1912dfa45a08b1c4))
* **website:** add consent line to the waitlist form ([b2a1529](https://github.com/johnny4young/puntovivo/commit/b2a1529b8fb7b6c7354d73e037e7d1c41e993295))


### Correcciones

* **dashboard:** reuse the sale business date and harden the receivables card ([b9fb8d0](https://github.com/johnny4young/puntovivo/commit/b9fb8d0973b7dd3bb81afe59c3b2524f21de228e))
* **payments:** exclude resolved surplus from the day close and limit deposit details ([6dd1b42](https://github.com/johnny4young/puntovivo/commit/6dd1b42467a7a282e3e72e14901f74848ca514b8))
* **payments:** keep voided deposits out of the day close and guard resolutions ([013042e](https://github.com/johnny4young/puntovivo/commit/013042e3c8c1d84fb1df8ea705197270debd0345))
* **payments:** report only received money for an accepted transfer shortfall ([44323ef](https://github.com/johnny4young/puntovivo/commit/44323efdf681aea74c801fb8034f4dc0a2afcc8c))
* **reports:** advertir cuando el CSV de facturas para Siigo omite anulaciones y devoluciones ([4321f66](https://github.com/johnny4young/puntovivo/commit/4321f66518e23a12ccf0962ab89250be10de6e82))
* **reports:** count every unresolved transfer state in the day close checklist ([feea126](https://github.com/johnny4young/puntovivo/commit/feea1260bfd06eb5fdc30ac3864a6df8c328c9ef))
* **reports:** do not count void_store_credit as an excluded event ([f9ab3ce](https://github.com/johnny4young/puntovivo/commit/f9ab3ce5585bdefd2d430377de9d10c46a60c4bc))
* **reports:** label the shrinkage bridge as all payment methods under a method filter ([d33086d](https://github.com/johnny4young/puntovivo/commit/d33086dd89dd4e8772e618a5f4856add4be662a3))
* **reports:** link only pending transfers from the day close checklist ([b7808b4](https://github.com/johnny4young/puntovivo/commit/b7808b4543b0a36f9f51744cd85411867b0f1e24))
* **reports:** scope shrinkage unit labels by tenant and format quantities by locale ([cf8a914](https://github.com/johnny4young/puntovivo/commit/cf8a914857b95ec631cac9c7103fd7dfb67d6b03))
* **reports:** value shrinkage on the COGS basis and classify reasons on whole words ([842717a](https://github.com/johnny4young/puntovivo/commit/842717a38ebbeed5112573be271accb6516d5b25))
* **reports:** warn when invoice CSV export omits voids and refunds ([636a930](https://github.com/johnny4young/puntovivo/commit/636a9300654ea81aeffe95400a91a243709e17ad))
* **ui:** cover Select placeholder and pin field contrast gates ([713894c](https://github.com/johnny4young/puntovivo/commit/713894c6164b0d2d0eb7e08a162a0f25aa5447dd))
* **ui:** fix dark transfer resolution radio contrast and mobile Companion header overflow ([3de652a](https://github.com/johnny4young/puntovivo/commit/3de652a215d2a914c694bb51805280cf5eb2b3ae))
* **ui:** readable placeholders and no bright field edge in dark ([5784f5f](https://github.com/johnny4young/puntovivo/commit/5784f5f037d6dc2d7c25ccca7b75d7f8fb5b6dd1))
* **website:** harden waitlist submit and RSS feed output ([eb04217](https://github.com/johnny4young/puntovivo/commit/eb042174aa3c9b3b9fb080469300358148f13bd4))
* **web:** widen bg-white contrast guard to every class carrier ([9ca6bc0](https://github.com/johnny4young/puntovivo/commit/9ca6bc0b018cff562c47be44e2c3a114dfa2ac14))


### Refactorizaciones

* **payments:** share the site-scoped tender lookup for transfer resolution ([0da9efb](https://github.com/johnny4young/puntovivo/commit/0da9efb141daef5a1538395d2db00aa7001b3a05))
* **reports:** reuse period summary for invoice CSV exclusions ([c2f7ee7](https://github.com/johnny4young/puntovivo/commit/c2f7ee7ba2c5ada00ac465558b97ad26889946e8))
* **web:** reuse class walker in bg-white contrast guard ([3e1e648](https://github.com/johnny4young/puntovivo/commit/3e1e64838a23717b420ea3c9ce13f08cc081be9a))

## [1.22.1](https://github.com/johnny4young/puntovivo/compare/v1.22.0...v1.22.1) (2026-12-16)


### Correcciones

* **deps:** raise semver security floor to 7.8.6 ([1e73ce4](https://github.com/johnny4young/puntovivo/commit/1e73ce42f8d6a1878484ab7d50c727d95f5b4269))
* **release:** confirm recovery codes in packaged desktop smoke ([50462f0](https://github.com/johnny4young/puntovivo/commit/50462f0880e207b4518448a2864af9234528226f))

## [1.22.0](https://github.com/johnny4young/puntovivo/compare/v1.21.0...v1.22.0) (2026-12-15)


### Funcionalidades

* **auth:** add local-CLI emergency admin recovery and post-login security notice ([97b7888](https://github.com/johnny4young/puntovivo/commit/97b7888691685924a95dd4ca899883d00d0a6155))
* **auth:** add opt-in Touch ID and Windows Hello admin recovery ([10cefe4](https://github.com/johnny4young/puntovivo/commit/10cefe471ea81901b4b35829ece194198ebb7d25))
* **auth:** cambio obligatorio tras contraseña asignada como opción de política ([9ada7fa](https://github.com/johnny4young/puntovivo/commit/9ada7fa8fdc49c4f997292c29bd6926fb4b412c9))
* **auth:** confirmar los codigos solo cuando el admin los guardo ([c90fcad](https://github.com/johnny4young/puntovivo/commit/c90fcadb514ed865d6fa25393dd4edd62526bbb9))
* **auth:** lote de 5 codigos de recuperacion y guardrails sin SMTP ([1308b5f](https://github.com/johnny4young/puntovivo/commit/1308b5fb123001df2f0f81e17ffda9162e75169e))
* **auth:** lote de 5 códigos de recuperación y guardrails sin SMTP (Parte 1/3) ([1813464](https://github.com/johnny4young/puntovivo/commit/181346426b582419e4cf4117aa587b50357419db))
* **auth:** pair a terminal from the sign-in form with a code ([ac33e3e](https://github.com/johnny4young/puntovivo/commit/ac33e3ece92cc35b4631cebd7f8c208d20e0be34))
* **auth:** política de contraseñas flexible por defecto y configurable por negocio ([a25897d](https://github.com/johnny4young/puntovivo/commit/a25897d5b188b507daad17521ea76961cf2ff809))
* **auth:** recuperación opcional con Touch ID / Windows Hello en Desktop (Fase 3 de [#647](https://github.com/johnny4young/puntovivo/issues/647)) ([9c6d6ef](https://github.com/johnny4young/puntovivo/commit/9c6d6efa9e1e83556ca71ce9da3fba85340e9bb5))
* **auth:** válvula de rescate CLI local con código temporal y aviso de seguridad (Fase 2 de [#647](https://github.com/johnny4young/puntovivo/issues/647)) ([90c412f](https://github.com/johnny4young/puntovivo/commit/90c412f6786a295b4ad0eca0af2bfcdd1054109b))
* **data-import:** permitir pegar celdas desde hojas de cálculo ([d30180b](https://github.com/johnny4young/puntovivo/commit/d30180b9d59924416a909a5a923c4fa76be4ef78))
* **db:** automatic encrypted pre-migration backup and downgrade recovery ([02eed2e](https://github.com/johnny4young/puntovivo/commit/02eed2efef4732555413bf214afd3b7ecd8ea28c))
* **db:** create encrypted pre-migration backup before Drizzle upgrades and surface recovery ([06aebe6](https://github.com/johnny4young/puntovivo/commit/06aebe6585b06d6cc18650dcd2679a505cf4c55a))
* **payroll:** add 2027 Colombia policy, multi-tranche provenance, and audited overrides ([488b85b](https://github.com/johnny4young/puntovivo/commit/488b85b823f545581d71d5f08e6b9bd5e275a30b))
* **payroll:** add Colombia 2027 policy, multi-tranche provenance, and audited overrides ([5d1ed5a](https://github.com/johnny4young/puntovivo/commit/5d1ed5af440717fee6344af53d6d349cab24d518))
* **products:** start a new product with a scanned barcode ([8b287c3](https://github.com/johnny4young/puntovivo/commit/8b287c3db6ace2ef34214401c14eb4f4089f2ca3))
* **quotations:** compartir cotizacion por WhatsApp y copiar texto ([1333701](https://github.com/johnny4young/puntovivo/commit/133370168706c3f1315cb2bf747c4413d0df5521))
* **quotations:** compartir cotizaciones por WhatsApp y portapapeles ([7b9c1a4](https://github.com/johnny4young/puntovivo/commit/7b9c1a40217cbba357c0a4a37e43575bf8530be1))
* **reports:** listar clientes con saldo de cartera negativo ([d627eb1](https://github.com/johnny4young/puntovivo/commit/d627eb1f0faef9df253e33007a9b2c5432c74211))
* **reports:** pagina de saldos negativos en el espacio Clientes ([0ebb1cd](https://github.com/johnny4young/puntovivo/commit/0ebb1cdd930ae234dc5b324083b250f72418db5a))
* **reports:** reporte de saldos negativos de cartera (solo lectura) ([c42a76c](https://github.com/johnny4young/puntovivo/commit/c42a76c2cad297d4d381f71a44a74d26d1c5b8ed))
* **sales:** fit the whole sale on register screens ([cccbff0](https://github.com/johnny4young/puntovivo/commit/cccbff0acf6aef97141a1498565027100c26f910))
* **sales:** remember where a weighed quantity came from ([8eb6f60](https://github.com/johnny4young/puntovivo/commit/8eb6f604b7692b280fa88646dc1ce17dcf2bd066))
* **ui:** simplificar ruta inicial de configuracion y ocultar tarifas redundantes ([e846fd7](https://github.com/johnny4young/puntovivo/commit/e846fd7dd9b003e77d5eed7b2d8eca7c8294569f))
* **ui:** simplificar ruta inicial de configuración y ocultar tarifas redundantes ([fc389a4](https://github.com/johnny4young/puntovivo/commit/fc389a48d33c4889cf3c8ca469af4e7e7511ee36))
* **website:** centro de documentación multi-página con verticales y guía v1.21.0 ([0d94651](https://github.com/johnny4young/puntovivo/commit/0d946510612d2d869b691353d30b9842c3fbe69f))


### Correcciones

* **ai:** correct 5.x cache prices and drop the retired model data migration ([5e77364](https://github.com/johnny4young/puntovivo/commit/5e7736477ee14fd86de1c2fbc3f12ca5a771f490))
* **ai:** harden model validation errors, provider switch reset, and pricing guards ([f0343bf](https://github.com/johnny4young/puntovivo/commit/f0343bfb61f383003355a13bcc8fb1a2374572c3))
* **ai:** price co-pilot steps separately and complete the retired model list ([4d38b91](https://github.com/johnny4young/puntovivo/commit/4d38b91b55dfe76689bb49dfa001b21e2d1c6a75))
* **ai:** scope AI_MODEL_* error copy to aiSettings namespace and format server files ([6839f6d](https://github.com/johnny4young/puntovivo/commit/6839f6d7215739e5b7557dc95fdd68df4a5f7371))
* **ai:** turn thinking off for Haiku 5.5 and replace unknown stored models ([896c0af](https://github.com/johnny4young/puntovivo/commit/896c0af2e6ec729b0f5c57fa3b86346f0baab59f))
* **ai:** update Anthropic 4.x/5.x pricing, set claude-haiku-5-5 default, and validate model overrides ([0790fdc](https://github.com/johnny4young/puntovivo/commit/0790fdcd153177c3f43c9ce87ac456b1a314c81e))
* **ai:** update model pricing, default to claude-haiku-5-5, and reject unknown models ([7026d5e](https://github.com/johnny4young/puntovivo/commit/7026d5e40ed077e4b90f3983f955d6d480390376))
* **audit:** accept barcode migration pending work once and in its exact shape ([1ec04cc](https://github.com/johnny4young/puntovivo/commit/1ec04ccba5ab114b55fd83278f1a69f5df75954b))
* **audit:** cerrar los hallazgos de la segunda revisión ([0376a82](https://github.com/johnny4young/puntovivo/commit/0376a82e154308426a7085a99cf283ec1ce0d3df))
* **audit:** corregir hallazgos de revision en desktop, servidor, fiscal y web ([3776936](https://github.com/johnny4young/puntovivo/commit/3776936f87fb460f02c05a899b0a4171dbe7cc50))
* **audit:** give every tenant a verified finish entry for the barcode migration ([dc1eb93](https://github.com/johnny4young/puntovivo/commit/dc1eb93d376fe4bfecaefaa2f7a389a13bc81db5))
* **audit:** keep the system as actor on redacted barcode migration rows ([98fcdea](https://github.com/johnny4young/puntovivo/commit/98fcdea61e7b8c66eef5988ee5eb639c96133bd9))
* **audit:** prove the barcode migration finish with a chained entry ([bb3d46a](https://github.com/johnny4young/puntovivo/commit/bb3d46a63851f993ab5439f6bff61fcd4ba068eb))
* **audit:** refuse barcode migration pending work once any of its rows is chained ([7bb73e5](https://github.com/johnny4young/puntovivo/commit/7bb73e5cc6487f458bc7a981f818cfe304a32604))
* **audit:** show barcode migration rows as a system change ([041f6d5](https://github.com/johnny4young/puntovivo/commit/041f6d5d4b7e1dc2a5ff45f8095496e5befb8596))
* **audit:** write a real barcode migration finish entry over a planted one ([5dd90cf](https://github.com/johnny4young/puntovivo/commit/5dd90cf5c3b9e55ce47a9d07d90a7749ef19dccb))
* **audit:** write the barcode migration finish entry under a fresh id ([5bb2099](https://github.com/johnny4young/puntovivo/commit/5bb2099d2ca2d884252957feb3a83aa11814c413))
* **auth:** acotar la cola de recuperacion y contar el intento antes de encolarlo ([25f4301](https://github.com/johnny4young/puntovivo/commit/25f430104a6d5085d75d2e5aabf06ea1e90a9d94))
* **auth:** caducidad de contraseña sin bloqueos al activarla ni en la caja ([fe00a79](https://github.com/johnny4young/puntovivo/commit/fe00a79a71e2c5fd3e2ad25f70abe4d2960cc4aa))
* **auth:** cerrar hallazgos de revisión de la política de contraseñas ([333bede](https://github.com/johnny4young/puntovivo/commit/333bede63a662cb46029c14c1641e86e13ced20c))
* **auth:** cerrar huecos de la revision de la parte 1 de codigos de recuperacion ([3d480e0](https://github.com/johnny4young/puntovivo/commit/3d480e00ac62652196e96180e59f3b6d5a1c4313))
* **auth:** copiar los códigos iniciales con el helper compartido ([faa0f30](https://github.com/johnny4young/puntovivo/commit/faa0f30960e8b9d6c6fa1d325d683f31c0cc2425))
* **auth:** end the sign-in of a hub till that nothing confines ([3db567d](https://github.com/johnny4young/puntovivo/commit/3db567d41dc201f17a1da9df91972d27f5605469))
* **auth:** enforce recovery code kind and emergency expiry in the database ([d371abf](https://github.com/johnny4young/puntovivo/commit/d371abf86bd087e89efcee41e5e9937a5db59ba0))
* **auth:** harden the emergency recovery CLI after review ([08039d3](https://github.com/johnny4young/puntovivo/commit/08039d3a168a815c59c0afcb5b500918fa5477e6))
* **auth:** make Windows Hello recovery reachable and alert admins on OS-auth resets ([23df93c](https://github.com/johnny4young/puntovivo/commit/23df93c4a80a7fcc66f694d137104deb8f4e0ade))
* **auth:** refrescar la pista de política tras un rechazo del servidor ([5d6f406](https://github.com/johnny4young/puntovivo/commit/5d6f40639b10c6b83ff91b8d4182936ddb5bbe28))
* **auth:** show emergency recovery notice to every admin and guard the server CLI ([ff3b732](https://github.com/johnny4young/puntovivo/commit/ff3b73240f17b7ca6af5bcd42a225b8d8ea8a70a))
* **auth:** show every unacknowledged recovery notice to each admin ([4f5a213](https://github.com/johnny4young/puntovivo/commit/4f5a213df1fe201eedb33d0ddc50a8779e2dd3d9))
* **auth:** verificar los codigos de recuperacion un intento a la vez ([f196d2e](https://github.com/johnny4young/puntovivo/commit/f196d2e3136db22e55e7515e8aa8695896530441))
* **backup:** keep copies of a retired key out of retention and recovery ([c2266f0](https://github.com/johnny4young/puntovivo/commit/c2266f0bc6f802420fb9694846374d25ba6f6541))
* **backup:** show current pre-migration copies and audit customer renames ([16fa9af](https://github.com/johnny4young/puntovivo/commit/16fa9af622286709bb2fb91cca988335391fecd2))
* **company:** keep Day-1 step badges monotonic and latch optional group on status shift ([cc78227](https://github.com/johnny4young/puntovivo/commit/cc7822710bc81bd5ceef9ae8f717be553000bf73))
* **company:** say that a key rotation deletes the pre-migration copies ([c3fe761](https://github.com/johnny4young/puntovivo/commit/c3fe7612075c96f79f942e56f41364974d035476))
* **company:** show the current pre-migration copies and what they are ([9a860d3](https://github.com/johnny4young/puntovivo/commit/9a860d3d0ea3c2ede6ca28282b5f211fd02e073b))
* **customers:** audit a rename with the previous and new name ([7897132](https://github.com/johnny4young/puntovivo/commit/78971324672f5413f98e42dc02a6f1ff9eaf957f))
* **customers:** conservar el error de unidad pagable antes del tope de saldo en el abono en caja ([cf70113](https://github.com/johnny4young/puntovivo/commit/cf701132a79c81bdadec81aec340e4187a716292))
* **customers:** exigir actor en el libro de cartera y restaurar etiqueta Excel / CSV ([25ccad2](https://github.com/johnny4young/puntovivo/commit/25ccad217df4aeababe1111d3efb64ebda87681b))
* **customers:** saldar en caja un saldo con residuo menor a una unidad pagable ([79adeec](https://github.com/johnny4young/puntovivo/commit/79adeec199ea71ff2b650a93d2c709dc5bf76bd1))
* **customers:** validar unidades pagables en abonos en efectivo por cartera ([338d925](https://github.com/johnny4young/puntovivo/commit/338d9257795bf2dc0de600d806ca0ead9d628538))
* **data-import:** isolate TSV/CSV header quote scanning and clear file input on paste ([bbae74a](https://github.com/johnny4young/puntovivo/commit/bbae74a1ddfc6d8b4559bc63988f0bb5a8140791))
* **data-import:** keep single-column pastes intact and restore focus after paste ([b66325e](https://github.com/johnny4young/puntovivo/commit/b66325ec2fe80238f33cb45d7c5c8ff759fcf0f8))
* **db:** fail closed on the downgrade safety copy and list backups without blocking main ([e6d963c](https://github.com/johnny4young/puntovivo/commit/e6d963c77f4f2e82e89db6c9f1ba7c1dcc3dae09))
* **db:** register migration 0125 in purchase-only legacy baseline marker ([93f3b8f](https://github.com/johnny4young/puntovivo/commit/93f3b8f9e4b68c5ea3097291a0043cc000b0514e))
* **deps:** subir el piso de seguridad de minimatch a 11.0.10 ([76c3f52](https://github.com/johnny4young/puntovivo/commit/76c3f52bcf186d08294d09d5cd1948cc384ae1a9))
* **desktop:** hacer durables las llaves, acotar esperas y avisar si el servidor no reinicia ([7a41b6c](https://github.com/johnny4young/puntovivo/commit/7a41b6cb1ff347e9b83e633d718e710f80daa1a7))
* **desktop:** make the emergency recovery result reachable on packaged Windows ([50b3f7b](https://github.com/johnny4young/puntovivo/commit/50b3f7b3aebfea89f004e1aad98775d905ceb357))
* **desktop:** refuse the boot downgrade restore without OS sign-in ([73e9cdd](https://github.com/johnny4young/puntovivo/commit/73e9cdd161da9513a671f9d133c348d0df77df9d))
* **devices:** confine only paired hub clients and require a pairing code ([40f604a](https://github.com/johnny4young/puntovivo/commit/40f604a55e79bb6b0215d6187bfdb4ce8f3ba6da))
* **devices:** pair a terminal and claim its code in one step ([27c6bee](https://github.com/johnny4young/puntovivo/commit/27c6bee594dcd7368b40ad417700cde12fbf06f9))
* **fiscal:** align the POS document and issuer profile with the DIAN annex ([abb5522](https://github.com/johnny4young/puntovivo/commit/abb552289af5f089ed5caf9a3a7caefed60bf7eb))
* **fiscal:** comparar la vigencia de numeración por día calendario colombiano ([acaddcc](https://github.com/johnny4young/puntovivo/commit/acaddccdc8ef905b219b1125e9b82f0b407023f1))
* **fiscal:** complete the billing reference of Colombian notes ([e206a47](https://github.com/johnny4young/puntovivo/commit/e206a47d4739c69280a08b0058086a88796fddb3))
* **fiscal:** complete what the DIAN adapter declares before it goes live ([973829e](https://github.com/johnny4young/puntovivo/commit/973829ef38705b9d3b674203ec366b13f5145489))
* **fiscal:** declare foreign buyer ids and keep one issue instant ([2f198d8](https://github.com/johnny4young/puntovivo/commit/2f198d888b299d01eff8e9c1cf7fcd3af03cd68f))
* **fiscal:** declare INC as the tax of an issuer outside VAT ([382db74](https://github.com/johnny4young/puntovivo/commit/382db748f75af4e66eea094f1641c8d1390128a2))
* **fiscal:** declare the buyer person type and regime of the customer record ([0a0b994](https://github.com/johnny4young/puntovivo/commit/0a0b994403d7397d468f8f02483758f8cd78a8fd))
* **fiscal:** declare the credit part of a split payment ([f6eae30](https://github.com/johnny4young/puntovivo/commit/f6eae30a4b3076ff236fe74393fcd6cc432e063c))
* **fiscal:** DIAN contingency types 03/04, 48h deadline, and signed XML retransmission ([#665](https://github.com/johnny4young/puntovivo/issues/665)) ([54bb2e4](https://github.com/johnny4young/puntovivo/commit/54bb2e47e372705900e0a5d5a109434c6ed3bda5))
* **fiscal:** DIAN reconciler for sent/contingency documents, per-tenant circuit breaker & retryDocument ([#662](https://github.com/johnny4young/puntovivo/issues/662)) ([035e628](https://github.com/johnny4young/puntovivo/commit/035e628a9d617b2b4396c661141d454c61dfd513))
* **fiscal:** DIAN UBL 2.1 mandatory issuer/buyer/PaymentMeans/DEE POS groups & fiscal profile UI ([#660](https://github.com/johnny4young/puntovivo/issues/660)) ([c31ee07](https://github.com/johnny4young/puntovivo/commit/c31ee07d1b363917bc3f6fdef71a48d585958cc9))
* **fiscal:** emit consumidor final with DIAN document type 13 without DV ([3202bca](https://github.com/johnny4young/puntovivo/commit/3202bcac19d40caf77f7d6c8ead1447b8e2dcaff))
* **fiscal:** emit DIAN Consumidor final as CC (13) without NIT check digit ([ef57d0a](https://github.com/johnny4young/puntovivo/commit/ef57d0a86ffe775e1aefe6dc10d544fa9e2987cc))
* **fiscal:** emit DIAN DiscrepancyResponse and typed correction concepts on NC/ND ([8300062](https://github.com/johnny4young/puntovivo/commit/8300062b41b5a47fbf0e2832e864ae97c33fdf57))
* **fiscal:** emit DIAN DiscrepancyResponse and typed correction concepts on NC/ND ([#663](https://github.com/johnny4young/puntovivo/issues/663)) ([0f795ba](https://github.com/johnny4young/puntovivo/commit/0f795bafc768cc5191397048f3a49032a8562291))
* **fiscal:** emit DIAN UBL 2.1 mandatory issuer, buyer, PaymentMeans, and DEE POS groups ([1507550](https://github.com/johnny4young/puntovivo/commit/1507550c53ffeb206a5bf2af4cccb79eed7b9399))
* **fiscal:** harden reconciler idempotency, retryDocument sent preservation, and circuit probe recovery ([b362000](https://github.com/johnny4young/puntovivo/commit/b3620007ed01fbeaa9c752dd987b6ee79b1ed85a))
* **fiscal:** implement DIAN contingency types 03/04, 48h deadline, and signed XML retransmission ([e8781ea](https://github.com/johnny4young/puntovivo/commit/e8781ea8ecf00b3b3bfebae4ab22dd6f43356989))
* **fiscal:** keep every document recoverable through outages and restarts ([0e919a8](https://github.com/johnny4young/puntovivo/commit/0e919a821d3bbacaf4f866b35c43a6c83d4fbf87))
* **fiscal:** keep the tax parity error ahead of the totals check ([7d9432a](https://github.com/johnny4young/puntovivo/commit/7d9432a238f918fe18d284af97ea332d6738de57))
* **fiscal:** model DIAN tip and service charge as header AllowanceCharge ([#664](https://github.com/johnny4young/puntovivo/issues/664)) ([ed12e8b](https://github.com/johnny4young/puntovivo/commit/ed12e8befa938431c192634fcfbf46d8bf96d343))
* **fiscal:** normalize legacy/punctuation buyer taxIds and canonicalize Consumidor final XML ([82b0534](https://github.com/johnny4young/puntovivo/commit/82b0534e7cf114d835c8046e203cc105daaf7f76))
* **fiscal:** reconcile DIAN totals before numbering and replay old returns once ([1f6e434](https://github.com/johnny4young/puntovivo/commit/1f6e434d771ff41a4bce1c47d23a9181802e5d30))
* **fiscal:** reconcile sent/contingency DIAN documents with per-tenant circuit breaker ([254487d](https://github.com/johnny4young/puntovivo/commit/254487d76704f502c859af5244ea6905a435e91c))
* **fiscal:** recover the start of an outage after a restart ([dc633bc](https://github.com/johnny4young/puntovivo/commit/dc633bc89e0c2173f11d13e28923f95c69262984))
* **fiscal:** refuse a tip above the sale total before it takes a number ([75aa75e](https://github.com/johnny4young/puntovivo/commit/75aa75e401d23a4094b0de0a3457cd947052b77e))
* **fiscal:** require the whole issuer profile for readiness in habilitacion ([75521af](https://github.com/johnny4young/puntovivo/commit/75521aff1b6bc6b4237184f279507f9faf466f9f))
* **fiscal:** serialize DIAN tip and service charge as header AllowanceCharge with ChargeTotalAmount ([47fa75b](https://github.com/johnny4young/puntovivo/commit/47fa75b2204cbeacf00ded8aea5013157f629dda))
* **fiscal:** set aside malformed rows and document the waiting states ([1ed785a](https://github.com/johnny4young/puntovivo/commit/1ed785a732a5d14640af9eafcfb0919a4516d198))
* **fiscal:** shorten the refused tip text to fit its table ([2b30bfa](https://github.com/johnny4young/puntovivo/commit/2b30bfafcceb13f2b6c4b38a90ee0520f42d68b2))
* **fiscal:** show the contingency number and keep the first one for audit ([76533f8](https://github.com/johnny4young/puntovivo/commit/76533f8bcc4196c42369a2ff9d0ca68d8acefb51))
* **fiscal:** stamp type 13 on a customer saved with the consumidor final id ([31111af](https://github.com/johnny4young/puntovivo/commit/31111af37d63987834c78eabf465712cbafe1624))
* **fiscal:** validate DIAN notes before numbering and write readable concepts ([b39b56b](https://github.com/johnny4young/puntovivo/commit/b39b56b61aebb607454fe8e525a53fda9a19e706))
* **inventory:** abrir en cero el saldo de una sede sin fila previa ([9ede2ba](https://github.com/johnny4young/puntovivo/commit/9ede2ba05479a8b224ca9a9dbb278ae10b2c64c9))
* **inventory:** adjust the stock the terminal shows ([fc9859d](https://github.com/johnny4young/puntovivo/commit/fc9859d68494aeb4ea64de2356d6e5bb98c5b441))
* **launch-migration:** record tsv as the audit source format for pasted cells ([266cca8](https://github.com/johnny4young/puntovivo/commit/266cca8ab9fc8d7afddad1726583e84f17cb3412))
* **payroll:** send annual parameter overrides through the command envelope ([c6ff6ec](https://github.com/johnny4young/puntovivo/commit/c6ff6ec41c518a0d199e2f6b66932e4231dd2257))
* **privacy:** anonimizar los datos del destinatario en los domicilios ([4e09d0e](https://github.com/johnny4young/puntovivo/commit/4e09d0ee924b8f7b398fc03c3dbd8526ec40033a))
* **privacy:** archive and unlink exclusive promotions on customer disposal ([6ec690e](https://github.com/johnny4young/puntovivo/commit/6ec690e2004887339623654db686271c50ba01b8))
* **privacy:** archive and unlink exclusive promotions on customer disposal ([#693](https://github.com/johnny4young/puntovivo/issues/693)) ([1a2aa75](https://github.com/johnny4young/puntovivo/commit/1a2aa757fea427697efa17b110da6f954cf5a0f0))
* **privacy:** clean the sync copies of sold promotion labels ([8d0327f](https://github.com/johnny4young/puntovivo/commit/8d0327fdeab51cdfe49059cb163ddd8a9ca0bb4e))
* **privacy:** conservar la dirección de los domicilios en curso y limpiarla al cerrarlos ([90f3b80](https://github.com/johnny4young/puntovivo/commit/90f3b804fe113947e28875d997f556ed2aa43184))
* **privacy:** erase a customer from promotions given to someone else ([45e3579](https://github.com/johnny4young/puntovivo/commit/45e3579e9058cccf56f3dd3943465effc4b62cbe))
* **privacy:** erase the former customer's name from reassigned promotions ([ae2080d](https://github.com/johnny4young/puntovivo/commit/ae2080dadda4c8aa7b0ba9cf43552b97f76fdc74))
* **privacy:** find reassigned promotions in every store ([f301e29](https://github.com/johnny4young/puntovivo/commit/f301e29ceb94d18c707b2d08cbe07279e686a2ff))
* **privacy:** scrub released promotion history on customer disposal ([49f5482](https://github.com/johnny4young/puntovivo/commit/49f548233c0dd6c51cc861128b69f9ef4a5113f9))
* **products:** add tenant_id to exact-search test fixture and format server files ([e4fdebf](https://github.com/johnny4young/puntovivo/commit/e4fdebf0f7c3351fd1c52ac46ec8ea3a00ed86fb))
* **products:** align barcode normalization, import preview and conflict copy ([38b4864](https://github.com/johnny4young/puntovivo/commit/38b4864ac5c39ae14ec2a1b1206a800028c663f7))
* **products:** chain only the audit rows the barcode migration wrote ([fbfc2e5](https://github.com/johnny4young/puntovivo/commit/fbfc2e59616339334256c8a90740bd7ebd197ee7))
* **products:** deduplicate cross-table barcodes, fix mega seed, and tighten lookups ([20d5b8b](https://github.com/johnny4young/puntovivo/commit/20d5b8bf845cefbf3c9c114ee22e61c3fee281da))
* **products:** enforce per-tenant unique product and packaging barcodes ([9098224](https://github.com/johnny4young/puntovivo/commit/90982248ef04a9ffaf792e17a819722f5b1305ce))
* **products:** enforce tenant-scoped unique product and packaging barcodes ([aca4789](https://github.com/johnny4young/puntovivo/commit/aca47899e9cf3dee0d911c5dad72c5a354310292))
* **products:** finish the barcode migration from persistent pending work ([2e04d86](https://github.com/johnny4young/puntovivo/commit/2e04d864567e74872fff2ca8fcbf1f6cb5b25403))
* **products:** finish the barcode migration in one step and sync its products ([7d6e054](https://github.com/johnny4young/puntovivo/commit/7d6e054b0800c29db43af4406fdbe3ed53e3f8d6))
* **products:** keep the packaging code that scans and sync the stored barcode ([7592d8f](https://github.com/johnny4young/puntovivo/commit/7592d8f018a42652a77530367aa295dc8a91013b))
* **products:** record the barcodes cleared by the uniqueness migration ([b5e1bc9](https://github.com/johnny4young/puntovivo/commit/b5e1bc9d5170a5b3d30b9c3fa994d1699444016c))
* **products:** reuse the cached margin when the column is reopened ([3ed633f](https://github.com/johnny4young/puntovivo/commit/3ed633f2c43fbf89a93a1514a2b32d9c77211173))
* **products:** scope barcode uniqueness to active products ([c1478f8](https://github.com/johnny4young/puntovivo/commit/c1478f87410581bd4a3d656ec98f89765e224707))
* **quotations:** acotar URL de WhatsApp al tope de Windows y endurecer vigencia ([7a929c7](https://github.com/johnny4young/puntovivo/commit/7a929c7893d6245f11f9acd92f88b9c584e515ea))
* **quotations:** copiar la cotización con el helper compartido ([fd5bb04](https://github.com/johnny4young/puntovivo/commit/fd5bb049c0ff4366b6d9fa13f63015251dd5d55c))
* **quotations:** limitar el envio por estado y no presentar una vigencia ilegible como abierta ([a3fda22](https://github.com/johnny4young/puntovivo/commit/a3fda2291e4dcfe63ef0ca21ba54b58dd9ba0ef2))
* **quotations:** restaurar el stub del portapapeles en el test y precisar el comentario del recorte ([c9e4c93](https://github.com/johnny4young/puntovivo/commit/c9e4c936c06b8be43b852c65c4bcb578f1a2c955))
* **receipts:** always print the DIAN legend and label type 03 invoices CUDE ([3e81dac](https://github.com/johnny4young/puntovivo/commit/3e81dac75624f279d0799f270b06a29a73adf138))
* **receipts:** guarantee mandatory fiscal QR and dynamic CUFE/CUDE labels across templates ([0c1359d](https://github.com/johnny4young/puntovivo/commit/0c1359d5dacfbee6661d2be1a66be214f9670aaf))
* **receipts:** harden fiscal QR sanitization, legend dedup, and editor detection ([67cf558](https://github.com/johnny4young/puntovivo/commit/67cf5586d1baf5637978c9a31163c9817e72d9dd))
* **receipts:** keep a fiscal QR block at the legal size on certified documents ([e257449](https://github.com/johnny4young/puntovivo/commit/e2574495d945c3c7f79b0d0de5de2ab3057b3b1e))
* **receipts:** print the fiscal QR at the size SAT and DIAN both accept ([e0ee277](https://github.com/johnny4young/puntovivo/commit/e0ee277c4e6fdcc61892e2760e59273296b567c2))
* **receipts:** unify fiscal CUFE/CUDE label and mandatory DIAN QR in templates ([192e8de](https://github.com/johnny4young/puntovivo/commit/192e8defc775b5dc44e800c28e2c2f841543a44b))
* **release:** empaquetar con pnpm exec para que Windows encuentre electron-builder ([3d68caa](https://github.com/johnny4young/puntovivo/commit/3d68caa7c5d5ae53c71ffc2154310ed3e3e58640))
* **release:** run electron-builder through pnpm exec so Windows packaging finds its bin ([b9df9b3](https://github.com/johnny4young/puntovivo/commit/b9df9b38c46f5fbc66cd7a4f3f11ea1051ae84e9))
* **reports:** alinear saldos negativos con la cartera del cliente ([c59c184](https://github.com/johnny4young/puntovivo/commit/c59c18405b1951941a161f3ba36a1e2154fd9f7e))
* **reports:** bound profit margin date range to 366 days, chunk monthly reads, and load product margin on demand ([d988a83](https://github.com/johnny4young/puntovivo/commit/d988a83fa2f67284fe07b54bd3fab546a4a298f1))
* **reports:** bound profit margin range, chunk by month, and load product margin on demand ([a9ef15d](https://github.com/johnny4young/puntovivo/commit/a9ef15d0b86f734fd08943c0e3ac432157fa69d8))
* **reports:** end the monthly split on far-future and inverted ranges ([9ef59f9](https://github.com/johnny4young/puntovivo/commit/9ef59f9d7e0afaa210b8abc593b4a60889a387a8))
* **reports:** exportar anulaciones como reversión y validar unidades pagables en abonos en efectivo por cartera ([ad1bb4e](https://github.com/johnny4young/puntovivo/commit/ad1bb4ebcb73f51d9d83629e13cccdf591c67f66))
* **reports:** exportar la anulacion de una venta de otro periodo como reversion ([9b831cd](https://github.com/johnny4young/puntovivo/commit/9b831cd6be8e2f62b39dc4cbd3bd3c4b4bb6cfd7))
* **reports:** exportar todos los saldos negativos en el CSV ([c95078e](https://github.com/johnny4young/puntovivo/commit/c95078e6717d5c29c3715b2158ae0e284e93f589))
* **reports:** incluir en la exportacion contable el credito a favor emitido por anulaciones ([50572cc](https://github.com/johnny4young/puntovivo/commit/50572cc312dbc9a32393d440f3b2830677557504))
* **reports:** keep a sale voided during the profit report in that report ([45fad4e](https://github.com/johnny4young/puntovivo/commit/45fad4ea2a669be4d77931cf1841d6382975d057))
* **reports:** quitar la doble extensión del CSV de rentabilidad ([6638aaa](https://github.com/johnny4young/puntovivo/commit/6638aaa3137c98b6be2cf232cf4f9fe74e1cdbf6))
* **reports:** start every profit margin batch from its own sale ids ([7404e27](https://github.com/johnny4young/puntovivo/commit/7404e27f90aaae5f4b3248fb746902443c3b84ee))
* **reports:** use slice-bounded index scans, clamp live upper bound, and surface 366-day limit in UI ([097121b](https://github.com/johnny4young/puntovivo/commit/097121b3bc000f5040cac538472bc828b2984e6d))
* **sales:** acotar reversión de cartera en devoluciones con abonos ([e5bdf03](https://github.com/johnny4young/puntovivo/commit/e5bdf03f605c691977d437527ae0a276243c075f))
* **sales:** align Spanish void copy to usted and sync web error codes ([6f54c69](https://github.com/johnny4young/puntovivo/commit/6f54c6943bfeb1f1d693c80afea2ecb502fa95b8))
* **sales:** keep the first digits of a scan when the screen is busy ([b37b4c2](https://github.com/johnny4young/puntovivo/commit/b37b4c20f6dce56e02ba3a597c57a3aff1d71e05))
* **sales:** keep the sound keys and undo on till screens ([f3464bf](https://github.com/johnny4young/puntovivo/commit/f3464bf41341bab15078ff6a3fd9566c57e8e420))
* **sales:** keep the suspended key readable on narrow phones ([3ba5b8a](https://github.com/johnny4young/puntovivo/commit/3ba5b8a20a8a651e4cf67f26468270ba11653807))
* **sales:** record cash outflow in active shift when voiding closed-shift sale ([a60dcca](https://github.com/johnny4young/puntovivo/commit/a60dcca5190140a9f67488eeaf24cdd47cdc5eec))
* **sales:** record cash outflow in active shift when voiding closed-shift sale ([#673](https://github.com/johnny4young/puntovivo/issues/673)) ([4258124](https://github.com/johnny4young/puntovivo/commit/4258124b631b67913a9ef0f01406af544fea2d04))
* **sales:** validar el desglose previsto de la devolucion y mantener unidades enteras ([fbd619e](https://github.com/johnny4young/puntovivo/commit/fbd619e8f3545657a70f876a0bcab0d3c5f391f6))
* **server:** cerrar fugas de la plataforma y acotar entradas sin límite ([660ab78](https://github.com/johnny4young/puntovivo/commit/660ab786dc9b04f67b40b74b0a115e83f096f3f4))
* **shell:** show loss-prevention alerts without the anomaly module ([6dd5610](https://github.com/johnny4young/puntovivo/commit/6dd561059ae22431023605cb1ee7d53712a65666))
* **sites:** check the recorded site before turning a terminal into a hub client ([1779465](https://github.com/johnny4young/puntovivo/commit/177946569a4eed32e97fce547789844e05d76720))
* **sites:** close the sync and webhook routers to a paired terminal by default ([7978bea](https://github.com/johnny4young/puntovivo/commit/7978bead6932c01bd84b181d7cb0b71671e0dfa3))
* **sites:** confine every site-owned record on paired terminals ([9bf49a0](https://github.com/johnny4young/puntovivo/commit/9bf49a0519bc7a5e217420f4d050333975978afd))
* **sites:** confine paired terminals by record and by default filter ([d2ad724](https://github.com/johnny4young/puntovivo/commit/d2ad72480af9e0790e12cc23c7f5add381af3c30))
* **sites:** enforce paired-device site boundaries and multi-site x-site-id ([01e6f54](https://github.com/johnny4young/puntovivo/commit/01e6f540825ec581fad33d62408c9eed3d001025))
* **sites:** enforce paired-device site boundaries and require x-site-id in multi-site tenants ([0e4dd76](https://github.com/johnny4young/puntovivo/commit/0e4dd7667e0786a46346895b6da84b08912c6e55))
* **sites:** keep a paired terminal to the figures of its own site ([e391e50](https://github.com/johnny4young/puntovivo/commit/e391e502387cd6d10ef90a998cf76072573f9d30))
* **sites:** keep the payment and sync queues off a paired terminal ([7073f40](https://github.com/johnny4young/puntovivo/commit/7073f400cfa2a683b546566c12b562364c47fd0c))
* **sites:** narrow every read that may omit its site ([5ef4c15](https://github.com/johnny4young/puntovivo/commit/5ef4c1504eaa6e605c23dfdc26430fe808f18470))
* **sites:** pair a till from sign-in and keep it to its own site ([150b160](https://github.com/johnny4young/puntovivo/commit/150b1605a792695af9f3a79ecbbd1fe9c711f28c))
* **sites:** preserve single-site fallback in requireRequestSiteId for direct callers ([72d93cb](https://github.com/johnny4young/puntovivo/commit/72d93cb1ddb038a2e64e3aa1893a00a4483534b1))
* **ui:** resolve pre-release QA contrast, till layout, and visual defects ([7185da6](https://github.com/johnny4young/puntovivo/commit/7185da69db6235d789f6ef304c65ad7cb3f7760c))
* **web:** copiar al portapapeles también sin contexto seguro ([1a06ffd](https://github.com/johnny4young/puntovivo/commit/1a06ffd87edab2d85e66261fe6dee9ffc7ab4bc1))
* **web:** corregir el cobro, el refresco de datos y la edición de productos ([5deb88f](https://github.com/johnny4young/puntovivo/commit/5deb88f477eda412e096ffcb9b7fbfd3666a05df))
* **web:** define every status color step in both themes ([b032648](https://github.com/johnny4young/puntovivo/commit/b032648f678e57d5a64e2a3bd168bd5d899020e4))
* **web:** evitar el zoom de iOS al copiar y probar los callers restantes ([46e4f1c](https://github.com/johnny4young/puntovivo/commit/46e4f1c900bdf7b4eb01bc99536ea22e0ab8250d))
* **web:** give fiscal contingency labels real theme colors ([8ffb093](https://github.com/johnny4young/puntovivo/commit/8ffb093e653a17707fb551b3102c9302e6bd2eef))
* **web:** make fixed-color text readable in the dark theme ([83759c8](https://github.com/johnny4young/puntovivo/commit/83759c8eca64161ac5169fcaff937aab135f1d8e))
* **web:** make primary buttons readable in the dark theme ([8ec5f14](https://github.com/johnny4young/puntovivo/commit/8ec5f1484595e15ebe547deb4050c55d13da488b))
* **web:** restore the full e2e suites and fix three defects they exposed ([a4dc1ad](https://github.com/johnny4young/puntovivo/commit/a4dc1ad5eeababfef9f29cc2d1d45f9557af5fad))
* **website:** alinear guía de corte con contrato vigente e identidad de cartera ([a942c07](https://github.com/johnny4young/puntovivo/commit/a942c07f09e1645df6dcd5f15f2e27497b2ba6df))
* **website:** forzar css-what 8.1.0 y aplicar la configuración del sitio en CI ([a0d3775](https://github.com/johnny4young/puntovivo/commit/a0d3775c51a5c9bcf7e937c731286196eacb575a))
* **website:** limitar la inflexión de la búsqueda a palabras completas ([ebf2301](https://github.com/johnny4young/puntovivo/commit/ebf230140c62f0ee751b0a30ce1299347e240c1e))
* **website:** mostrar estado de error cuando falla copiar el enlace de sección ([cfb302e](https://github.com/johnny4young/puntovivo/commit/cfb302e00e3564938cce4ec08a3a419bf1e81893))
* **website:** precisar copy de stock inicial y endurecer test del invariante auditado ([1c21e20](https://github.com/johnny4young/puntovivo/commit/1c21e20381b45d18068e3d394cc8a653821607ec))
* **website:** preservar orden de cascada de Base.css, quitar estado.css sin uso e incluir OFL-1.1 íntegra ([476ef2a](https://github.com/johnny4young/puntovivo/commit/476ef2a4cd076e58a37d496acbc4ff54f1e1e041))
* **website:** reabrir navegación al ensanchar, TOC del FAQ y pruebas de enlaces ([08e1b9a](https://github.com/johnny4young/puntovivo/commit/08e1b9a9413723dca03460205f59802085e61c33))
* **website:** restaurar cascada de la portada y calibrar fuentes de respaldo ([67a88e8](https://github.com/johnny4young/puntovivo/commit/67a88e8252860ec3ca84e60095adfb40159484ed))
* **website:** robustecer visor, copiado de enlace y filtro de FAQ ([4091410](https://github.com/johnny4young/puntovivo/commit/4091410d59c78c9ae435d3e665f6efe8193c1b7d))
* **web:** textareas que crecen con su contenido ([6ae3a71](https://github.com/johnny4young/puntovivo/commit/6ae3a717f219e6b355d15680059743be648a05ab))
* **web:** tighten exclusive promotion disposal copy for bundle budget ([56dd470](https://github.com/johnny4young/puntovivo/commit/56dd470c95f0da6f3761dce66557a555d51f076d))
* **web:** use the paired foreground on primary buttons ([ce7bebf](https://github.com/johnny4young/puntovivo/commit/ce7bebf056ebf822ce0553ce62cbcfd39873302f))


### Rendimiento

* **website:** autoalojar fuentes críticas y dividir CSS por ruta ([e949912](https://github.com/johnny4young/puntovivo/commit/e94991270a7d847bb6c657b458cd84dfa09b1709))
* **website:** desbloquear Google Fonts, eliminar CLS de búsqueda y añadir caché en Cloudflare Pages ([3826e7d](https://github.com/johnny4young/puntovivo/commit/3826e7d2fcbe1de31bf9971dfe0be309a74c983d))


### Refactorizaciones

* **desktop:** acortar el comentario del tope de impresión ([3684edd](https://github.com/johnny4young/puntovivo/commit/3684eddf4182cf455c521a8a6a9d2dc0e25ebdae))
* **fiscal:** narrow the consumidor final fix to the stored buyer type ([cbbb6b8](https://github.com/johnny4young/puntovivo/commit/cbbb6b8d822b463ebad1a6638f52f5885fffef96))
* **operations:** name the recovery checklist blocked tone blocker ([ae75401](https://github.com/johnny4young/puntovivo/commit/ae75401b70bf2b8457b375cf5f670dbb68e64093))
* **receipts:** share the fiscal appendix QR guard and drop the editor warning ([3de39ec](https://github.com/johnny4young/puntovivo/commit/3de39ecc5ffb6ac53ea7f85a814a32f4e0d68215))
* **reports:** reutilizar la fila por linea del CSV generico para el credito por anulacion ([633ebe4](https://github.com/johnny4young/puntovivo/commit/633ebe49e0091f3139a2b3baa37a904aeb5fe7d7))
* **reports:** share the 366-day profitability limit between page and API ([ef0093a](https://github.com/johnny4young/puntovivo/commit/ef0093ae955abd9b9be097135cf6e5f4482138c7))
* **sales:** narrow tier metadata once in hasCartTierPricing ([96bf875](https://github.com/johnny4young/puntovivo/commit/96bf875c2d11395d29027d75089739e3b9ed8f23))

## [1.21.0](https://github.com/johnny4young/puntovivo/compare/v1.20.1...v1.21.0) (2026-12-03)


### Funcionalidades

* **payments:** accumulate manual transfer deposits and reconcile them ([a3e92f8](https://github.com/johnny4young/puntovivo/commit/a3e92f85ccab97ba2911c1db47b1c1da10c072d3))
* **payments:** accumulate manual transfer deposits and reconcile them in Operations ([5074b79](https://github.com/johnny4young/puntovivo/commit/5074b7937db438ec145d018736d8aca59ad0930f))
* **payments:** record the static QR on screen and give transfer tenders a lifecycle ([d6f5c82](https://github.com/johnny4young/puntovivo/commit/d6f5c8251123eb8fa3d4c1fb708a752d8a246d05))
* **reports:** agregar filtros, comisiones y sub-canales a rentabilidad por medio de pago ([77c451d](https://github.com/johnny4young/puntovivo/commit/77c451de5fb4799136480cd3ffc4e314c3aba1e0))
* **reports:** break down profitability by payment method and align local dates ([2db1590](https://github.com/johnny4young/puntovivo/commit/2db1590b41ac48f723c89cb717aa43b0bba5a133))
* **reports:** gate profitability to admins and clarify the payment-method totals ([028d998](https://github.com/johnny4young/puntovivo/commit/028d9984ecd3ebcedf8aa1a07253b3258e36f576))
* **reports:** print the transfer evidence and split it in the day close ([0b0fa5f](https://github.com/johnny4young/puntovivo/commit/0b0fa5f71f148038f7eb516e2f2fd6b6b90d5337))
* **reports:** rentabilidad por medio de pago, sub-canales, comisiones y filtros ([97434cc](https://github.com/johnny4young/puntovivo/commit/97434ccb2ab24ae31c2284d71079c43f07c94ee0))


### Correcciones

* **backup:** close the backup source connection when its setup throws ([d4feafe](https://github.com/johnny4young/puntovivo/commit/d4feafe1a63177d3f16c1d238f77064b4ee785bc))
* **ci:** harden Windows Electron main-thread gate against host I/O stalls ([3d94a53](https://github.com/johnny4young/puntovivo/commit/3d94a535878180586878f1a6954cbf2b6fd14d6c))
* combinar comisiones por medio de pago y normalizar fechas de rentabilidad ([8ec3c8f](https://github.com/johnny4young/puntovivo/commit/8ec3c8fb196ce088ffd25f7bf38e7de550eff69e))
* **deps:** adapt to the i18next 27 and xmldom 0.9 types ([3c74b04](https://github.com/johnny4young/puntovivo/commit/3c74b04df34c7dfb589eaca59819035bc2e5bf8a))
* **payments:** adopt migration 0117, refresh contract snapshot and clear lint warnings ([a018de6](https://github.com/johnny4young/puntovivo/commit/a018de60c8b18c0ad0c4ffd02461f3dde4189425))
* **payments:** bound the reconciliation counters to the current day ([6bfb442](https://github.com/johnny4young/puntovivo/commit/6bfb4423612404ce86dbb4f5f4050889a0d8bcd8))
* **payments:** compute server deposit metrics, prune dead symbols and polish Spanish copy ([a6f02eb](https://github.com/johnny4young/puntovivo/commit/a6f02eb5a79e218afe9a8a9078eddef4238c1407))
* **payments:** count open QR presentations on the server ([35bde93](https://github.com/johnny4young/puntovivo/commit/35bde93965aee7ceaae76a1bf99f3d971795da91))
* **payments:** drop the client fallback for deposit metrics ([fa885ad](https://github.com/johnny4young/puntovivo/commit/fa885ad57d856ca7d50db82b8ae05db780530d4e))
* **payments:** drop the QR preview note and shorten the static QR warning ([ee3c9db](https://github.com/johnny4young/puntovivo/commit/ee3c9dbda94a8ecd70321c4505bcbe5f4b32fb6d))
* **payments:** harden transfer reconciliation counters, outbox filters and UI state ([805ce2e](https://github.com/johnny4young/puntovivo/commit/805ce2ea2cba4629736d144bb8126d33bc1c338f))
* **payments:** link QR presentations from real sales and close review gaps ([9a80b50](https://github.com/johnny4young/puntovivo/commit/9a80b50f9328323a8a89cf3acc97e6893b6bfde2))
* **payments:** localize presentation conflicts and cover the presentation procedures ([ca6fa73](https://github.com/johnny4young/puntovivo/commit/ca6fa7319ebd9b1b4d304dab2ac2e580ee3b79d2))
* **payments:** remove dead outbox props, filler copy, phase tags and harden section tests ([f753843](https://github.com/johnny4young/puntovivo/commit/f7538438472015dee696f4b8479c21291b7d3951))
* **payments:** repair CI and harden QR presentations and manual deposits ([01894a0](https://github.com/johnny4young/puntovivo/commit/01894a027524be0a9e60a7e2dfd062d81d914937))
* **payments:** replace closed presentations and preview only valid QR payloads ([b17781b](https://github.com/johnny4young/puntovivo/commit/b17781bfd1b7b8dea4d97c13eacc04df5d635d97))
* **payments:** resolve PR 594 adversarial review and tenant-isolation findings ([6cccc3a](https://github.com/johnny4young/puntovivo/commit/6cccc3a015c7ff2970faf455dad6488f90ad990f))
* **payments:** rotate expired QR presentations and drop the web-only deposit audit action ([f762dbe](https://github.com/johnny4young/puntovivo/commit/f762dbee6b3cd24ffd3df20771563cd035089a6b))
* **payments:** scope the empty deposit outcome to this dialog ([f8bfa13](https://github.com/johnny4young/puntovivo/commit/f8bfa13a3c91e32126f3fdfa4cfe1e9c9aef9526))
* **payments:** stamp provider approvals and drop the dead confirmed-amount gate ([7387928](https://github.com/johnny4young/puntovivo/commit/7387928bf183928187f3dc410efc6a62928494bf))
* **payments:** window deposit metrics by deposit date and reread on conflict ([09f1280](https://github.com/johnny4young/puntovivo/commit/09f1280a837af0546f3f6447c5c852c6655db528))
* **reports:** align the day-close transfer split with the receipt ([7b1fa02](https://github.com/johnny4young/puntovivo/commit/7b1fa02feb8418fc15c74cfe0ad6613709d22592))
* **reports:** book zero-tender unpaid sales as credit and skip idle profit refetch ([ba0f11f](https://github.com/johnny4young/puntovivo/commit/ba0f11f7ad0bf5a5047c08d4da10709667dbd464))
* **reports:** compare profit fromDate and toDate as instants ([10fd7e8](https://github.com/johnny4young/puntovivo/commit/10fd7e897c473a9c623690db2369e13e41cfc932))
* **reports:** harden transfer day-close aggregation and receipt totals ([b0450a1](https://github.com/johnny4young/puntovivo/commit/b0450a1b79398231783c1edd23e0484cbf0c8a0d))
* **reports:** lazy-load the day-close transfer panel to keep the page chunk in budget ([0594d17](https://github.com/johnny4young/puntovivo/commit/0594d175215e6af044ab8e6d7afed8cb6d814008))
* **reports:** split filtered profit by value and book comped-ticket fees once ([ad3c65a](https://github.com/johnny4young/puntovivo/commit/ad3c65a42d2ae9d298eaaeccb3dee1fa08554ef2))
* **settings:** merge payment fee rate updates instead of replacing the map ([18db07e](https://github.com/johnny4young/puntovivo/commit/18db07e3d5b997330e1862e85c4d344e8928274c))
* **website:** polish dark mode, mobile layout, a11y, and interactive demos ([5f02088](https://github.com/johnny4young/puntovivo/commit/5f0208883cea68bfc8e546fd243784d033e05653))


### Colaboraciones

Agradecemos a [@Andresdotdev](https://github.com/Andresdotdev) por sus contribuciones en este release:

* **payments:** record the static QR on screen and give transfer tenders a lifecycle ([#592](https://github.com/johnny4young/puntovivo/pull/592))
* **payments:** accumulate manual transfer deposits and reconcile them in Operations ([#594](https://github.com/johnny4young/puntovivo/pull/594))
* **reports:** print the transfer evidence and split it in the day close ([#595](https://github.com/johnny4young/puntovivo/pull/595))

## [1.20.1](https://github.com/johnny4young/puntovivo/compare/v1.20.0...v1.20.1) (2026-11-29)


### Correcciones

* **e2e:** open header shift menu before drawer actions in web E2E and curate v1.20.1 notes ([7a103d5](https://github.com/johnny4young/puntovivo/commit/7a103d513e2e339d4fd509cde02dc7063d7779f6))

## [1.20.0](https://github.com/johnny4young/puntovivo/compare/v1.19.0...v1.20.0) (2026-11-28)


### Funcionalidades

* **approvals:** show the approver the discount limit, margin and customer habit ([3d021a7](https://github.com/johnny4young/puntovivo/commit/3d021a7445b44ddf161b83a23e714b5bbeae1ca5))
* **audit:** record catalog and numbering changes ([547b9dd](https://github.com/johnny4young/puntovivo/commit/547b9dd660263f063c310ac2297612b11962d3b8))
* **auth:** open each business profile on its register ([59adb11](https://github.com/johnny4young/puntovivo/commit/59adb1136b3e343e03df38439c85d94f884d51f0))
* **cash-sessions:** hand a register to the next cashier with a blind count ([a609b97](https://github.com/johnny4young/puntovivo/commit/a609b97e9f5e30af8dd8b2a7bba6503b960f5382))
* **cash-sessions:** hand over and receive the register from the till ([bed583b](https://github.com/johnny4young/puntovivo/commit/bed583b8d4459db20dcf011c4802f8094f46d504))
* **companion:** give the owner a phone to follow the day and decide approvals ([9dd803b](https://github.com/johnny4young/puntovivo/commit/9dd803b15b506a393fcd3c99e208afe029550c7f))
* **companion:** send owner push when an approval waits, a handoff is done or the day is sealed ([3fd1509](https://github.com/johnny4young/puntovivo/commit/3fd150912dd7fa6c5afe54f8220c1374227beea0))
* **companion:** show the owner a morning recap before the store opens ([62ba3ff](https://github.com/johnny4young/puntovivo/commit/62ba3ffa9ed88a7f9d8420ef7911f68828a9324e))
* **dashboard:** close the day from Hoy with a guided count, compare and sign ([51099d7](https://github.com/johnny4young/puntovivo/commit/51099d7f36b88f7487b3eadf5d963e9cea5158a2))
* **dashboard:** draw the day arc when the manager expands the day ([fd2b095](https://github.com/johnny4young/puntovivo/commit/fd2b09516e9dbe5accf3defa6226792996d21dc4))
* **dashboard:** show what the cashier reported on Pendiente incident rows ([a6ef4aa](https://github.com/johnny4young/puntovivo/commit/a6ef4aa45db470d970aa8604c3f79ea3cf1070a4))
* **fiscal:** add DIAN direct engine, Ed25519 updater verifier, and usted docs sync ([850c30b](https://github.com/johnny4young/puntovivo/commit/850c30b68eea5168b465bfc08f9cd31a3653ef53))
* **fiscal:** motor DIAN directo (UBL 2.1, XAdES-EPES, SOAP 1.2), firma Ed25519 desktop y sync docs/website ([5f09f59](https://github.com/johnny4young/puntovivo/commit/5f09f59704d0d74db42c2b2ca80df1931e26d477))
* **import:** import price tiers 2 and 3, Windows CSVs, a Mónica profile and 2,000 products per file ([#515](https://github.com/johnny4young/puntovivo/issues/515)) ([ea2a1f5](https://github.com/johnny4young/puntovivo/commit/ea2a1f58314496afadb0365fd7d97cc4c59129cd))
* **operations:** give the owner a morning recap of yesterday and the day ahead ([a15940a](https://github.com/johnny4young/puntovivo/commit/a15940a40d5a421c054ff9ed5dd7b5dcb3c7343a))
* **operations:** give the owner phone a day curve, ticket totals and live refresh ([81352fe](https://github.com/johnny4young/puntovivo/commit/81352fe39d2f716b1d35f40c2178fc5ea7bb0313))
* **orders:** print a purchase order for the supplier ([f4fad05](https://github.com/johnny4young/puntovivo/commit/f4fad051cdd4816f87f88faf763ebffa8c300eee))
* **payables:** consolidate several purchases into one supplier invoice ([a11e894](https://github.com/johnny4young/puntovivo/commit/a11e8949eecb2a3b997222147bdde63628345854))
* **payables:** consolidate several purchases into one supplier invoice ([14450b1](https://github.com/johnny4young/puntovivo/commit/14450b14fa7ebe41425c400c7c642fdac4721adf))
* **payments:** confirm transfer charges by themselves when a wallet provider is live ([8d3f04b](https://github.com/johnny4young/puntovivo/commit/8d3f04b1295134ac554ce3b55b8025d8cca515e5))
* **payments:** store where each site receives transfers and build its QR ([329bc95](https://github.com/johnny4young/puntovivo/commit/329bc95846b563460ddee2c816357a0363299dc5))
* **pharmacy:** add lot fractionation, per-dose generics, Res. 1403 logbook, INVIMA/CUM import and FNE controls ([c933fd5](https://github.com/johnny4young/puntovivo/commit/c933fd5fc379dd14b15e6d804632c7c0d62c5892))
* **pharmacy:** cierre operativo de droguerías (fraccionamiento, comparador por dosis, bitácora 1403, INVIMA/CUM y FNE) ([ccf8b68](https://github.com/johnny4young/puntovivo/commit/ccf8b680df11e8f88edbe04ed28fe850b46a0c42))
* **pharmacy:** suggest cheaper equivalents of a medicine at the site ([575e7d1](https://github.com/johnny4young/puntovivo/commit/575e7d1442d2d26eaba9dba392bf6cc0ad360724))
* **products:** return stock at the other sites in product search ([8ba4231](https://github.com/johnny4young/puntovivo/commit/8ba4231cb52ae1acff42c695a2d29da457bd37e0))
* **purchases:** record the receiving document and attach its image ([59edd63](https://github.com/johnny4young/puntovivo/commit/59edd63f4de0021e57b4a8fdf8a70703a7586e89))
* **repo:** review outside pull requests and issues with Centinela ([441eb21](https://github.com/johnny4young/puntovivo/commit/441eb2105d117aa7405cbfa42dd9a200cc7c83fc))
* **restaurants:** add order channels and the selected table to the floor map ([3f0dd7b](https://github.com/johnny4young/puntovivo/commit/3f0dd7b26fbff4a83358187f5642c904e765f67d))
* **restaurants:** add rounds, station comandas, precheck, equal/shared split and modifier BOM ([18b15a9](https://github.com/johnny4young/puntovivo/commit/18b15a9dd9bbc5ea7296d6e249aa04ad9b7550aa))
* **restaurants:** cierre operativo de restaurantes (rondas, comandas térmicas, precuenta, división igualitaria/compartida y receta en modificadores) ([33c55e4](https://github.com/johnny4young/puntovivo/commit/33c55e411032619620a1bc74ade1fb1c53a281ee))
* **restaurants:** group modifier options per dish with choice rules ([e97a091](https://github.com/johnny4young/puntovivo/commit/e97a0915b3e7bb514b5ec96e89e82af314d7a8bd))
* **restaurants:** order each plate on its own sheet and send rounds ([cb6b233](https://github.com/johnny4young/puntovivo/commit/cb6b2333fca41db0a047b9cfb40d4c8c79b7f63f))
* **restaurants:** show each table's time, amount and state on the floor map ([e57c3b8](https://github.com/johnny4young/puntovivo/commit/e57c3b84032687d14456f5a71e2ccae3c752ed2c))
* **restaurants:** split a table's bill by diner and show tip amounts ([4ce2bff](https://github.com/johnny4young/puntovivo/commit/4ce2bff124e0f093b30ec104759003c004e66de8))
* **retail:** add promotions v2, bundles, shelf labels, GS1 divisor and device sessions ([ab2ecc5](https://github.com/johnny4young/puntovivo/commit/ab2ecc5bf9a11a8672bf79cb7fba4b6cfdee8089))
* **retail:** promociones v2, combos/kits, etiquetas de góndola, escala GS1 y sesiones por terminal ([a0b72b4](https://github.com/johnny4young/puntovivo/commit/a0b72b49ca0559495a62d0d67b07a0a7cba100ec))
* **retail:** settle band 5 design follow-ups for combos, promotions, labels and device sessions ([dd990aa](https://github.com/johnny4young/puntovivo/commit/dd990aa581193e26ed5a783f0ec4724c31226fa6))
* **sales:** ask how much a by-weight product weighed ([b149f56](https://github.com/johnny4young/puntovivo/commit/b149f56fc8ee449bc8e03c3aeb878eb9898bb057))
* **sales:** charge by transfer with the store QR and edit destinations in settings ([80d69e1](https://github.com/johnny4young/puntovivo/commit/80d69e1f1d1affb8e966f8f6158585b833e3bcef))
* **sales:** give split, credit and electronic invoice their own charge states ([cd764c0](https://github.com/johnny4young/puntovivo/commit/cd764c02de7e062cc08383d4dca46a912a933336))
* **sales:** list today's returnable sales and preview the refund approval ([a310c11](https://github.com/johnny4young/puntovivo/commit/a310c11f9f9eabe93200923d66813404619170af))
* **sales:** make the change the hero of the cash charge ([0df0b4e](https://github.com/johnny4young/puntovivo/commit/0df0b4e7c14eab54e03dad1634dd6183ea9c21be))
* **sales:** open the Novedad sheet from F9 over the register ([414ecc5](https://github.com/johnny4young/puntovivo/commit/414ecc5e5e9c2be2e87f253aa48513c1ab7280c0))
* **sales:** read the counter scale into the weight panel ([28afcca](https://github.com/johnny4young/puntovivo/commit/28afcca9c50bd1b1d042ed693bdd227a8cb5fc3c))
* **sales:** render the lot, unit and quotation zones by business profile ([be98033](https://github.com/johnny4young/puntovivo/commit/be98033c13b253d779f335f4c6caa809423c4d1f))
* **sales:** scan barcodes with the phone camera in any secure browser ([834bd07](https://github.com/johnny4young/puntovivo/commit/834bd07a48507b193b63a87cfc873ad2bcc74e3f))
* **sales:** sell from a phone with key chips, a compact ticket and a pinned charge bar ([8adaf39](https://github.com/johnny4young/puntovivo/commit/8adaf399661dfe3e02f7d4677eab68ec51c15def))
* **sales:** sell hardware in units, cuts, tiers and job-site deliveries ([3026854](https://github.com/johnny4young/puntovivo/commit/3026854cb2c3a670e6b645df21f61a81b7d3c4e5))
* **sales:** shape the register by business profile with switchable zones ([3bb711a](https://github.com/johnny4young/puntovivo/commit/3bb711a5705eca3099a032eeb3dc418168d94bc3))
* **sales:** show lot, sale class and prescription state for medicines ([f05d3cb](https://github.com/johnny4young/puntovivo/commit/f05d3cb5272cba23ecd0a4089af4a7a7b53fa8b4))
* **sales:** show the customer account and take an abono at the register ([96c4bde](https://github.com/johnny4young/puntovivo/commit/96c4bdefef56abccebad05ac3ae4e1bebed1dcdd))
* **sales:** take returns by receipt from a sheet over the register ([061e4da](https://github.com/johnny4young/puntovivo/commit/061e4dad0c26e0ebefc7e2de106d5796854739cd))
* **sequentials:** preselect the only active site in the numbering form ([2a00a29](https://github.com/johnny4young/puntovivo/commit/2a00a29d977cafb29c2c6885497e28b43b20ea51))
* **server:** let a cashier call the manager from the till ([0d9e497](https://github.com/johnny4young/puntovivo/commit/0d9e497fd7e5b49d4fd53a8371cbf91bac4a0324))
* **server:** let the till read product stock and today's last incident ([295ab5e](https://github.com/johnny4young/puntovivo/commit/295ab5e4a5f77dc441cb16f1cc0cc7f824c4ca36))
* **ux:** Banda 3 — POS simplificado, POS táctil completo, contraste oscuro, A11y y copy ES ([74ba44c](https://github.com/johnny4young/puntovivo/commit/74ba44c80f2cf4a94ba2242070d7e3ce7c8e505c))
* **ux:** simplify POS, complete touch POS, fix dark contrast, a11y and ES copy ([7702f6a](https://github.com/johnny4young/puntovivo/commit/7702f6a6fcf16e7b568fdbdb64a1ecdbc1472c93))


### Correcciones

* **approvals:** close review gaps in the approval context ([d4a87ba](https://github.com/johnny4young/puntovivo/commit/d4a87bae5990968d15df3d4d141c4f47c0f3d40b))
* **audit:** name the resource and translate roles in the audit history ([854fdaa](https://github.com/johnny4young/puntovivo/commit/854fdaad3c2d9dd844262143702b5e078ac7f5c8))
* **auth:** announce the sign-in error to screen readers ([cdff043](https://github.com/johnny4young/puntovivo/commit/cdff043a551fe0fa496280ce0c768f23098d95af))
* **auth:** never leave a cashier waiting on the touch register ([8d9c95c](https://github.com/johnny4young/puntovivo/commit/8d9c95cc5d94e74d5f53f2e2305e623b85530f11))
* **cash-sessions:** close the gaps review found in the relevo sheets ([fbc44ea](https://github.com/johnny4young/puntovivo/commit/fbc44eac19ad2f447940fed3a1fc313b1fe6e9e7))
* **cash-sessions:** keep handed-over sales with the receiver and audit replaced handoffs ([e6d1b06](https://github.com/johnny4young/puntovivo/commit/e6d1b0658d84ac1856dcc572d4c1ed2caf3462d3))
* **centinela:** grant caller job permissions on Tier 2 execute workflow ([1686184](https://github.com/johnny4young/puntovivo/commit/1686184ed4853edc3c156c1f2c5bf87a4e4d0348))
* **ci:** estabilizar gate main-thread Electron en Windows y respetar regla de mayoría ([b7980d9](https://github.com/johnny4young/puntovivo/commit/b7980d992f3b661399c1bec480bd647955e72842))
* **ci:** stabilize Windows Electron main-thread gate and enforce majority rule ([a0bb520](https://github.com/johnny4young/puntovivo/commit/a0bb520fec3dd0c967dac7c813494a6be6d2a168))
* **companion:** close review gaps in owner push ([44a0c0c](https://github.com/johnny4young/puntovivo/commit/44a0c0cf5f7a3e29d80f90f483d58b10b8ca0f64))
* **companion:** close review gaps in the owner phone ([b4c8266](https://github.com/johnny4young/puntovivo/commit/b4c82664140aa62fb2031dc95fcbf64378d2cdcb))
* **companion:** keep the morning recap honest about backups, late closes and the DIAN ([afd40dc](https://github.com/johnny4young/puntovivo/commit/afd40dc657a488de7fa04038dfeb42f90dfea4e4))
* **companion:** move a push endpoint to another person only with its browser keys ([03b27d5](https://github.com/johnny4young/puntovivo/commit/03b27d537fa65d2af4c0926b20f7b7b578cce7dc))
* **company:** agree readiness counts with their nouns ([61e101d](https://github.com/johnny4young/puntovivo/commit/61e101d6ec2a4b16ede8065a9c740ac9aad4203f))
* **company:** say Required once on a missing guided setup step ([3252b00](https://github.com/johnny4young/puntovivo/commit/3252b006710a3e5b10a47fa5ca7c19d8b9f35ad3))
* **customers:** let cashiers read the balance a credit sale projects against ([e67786a](https://github.com/johnny4young/puntovivo/commit/e67786ad2abd32c38d681a8cf1464065ad870169))
* **customers:** seed customer reference lists for the install country ([537ff1c](https://github.com/johnny4young/puntovivo/commit/537ff1c4551e0ecf3e87c598dc6d1193d5124da8))
* **dashboard:** call the sale count a sales count, not orders ([f5e9b2b](https://github.com/johnny4young/puntovivo/commit/f5e9b2b4788a461335b868b0e16788a70a0d18fd))
* **dashboard:** close the gaps review found in the day band and handoff ([b30e6a5](https://github.com/johnny4young/puntovivo/commit/b30e6a520bbe57e296f1fa6815f91ec83e85a86e))
* **dashboard:** close the gaps review found in the guided close ([1b18846](https://github.com/johnny4young/puntovivo/commit/1b18846818718b8ab441bf079ae4d51cc52d69a5))
* **dashboard:** hide the DIAN status while electronic invoicing is off ([3a278cc](https://github.com/johnny4young/puntovivo/commit/3a278cc63096343e25d343d1628dbecf3f177862))
* **dashboard:** hide the latest-day figure only once Hoy shows today ([3d78f59](https://github.com/johnny4young/puntovivo/commit/3d78f59e5a88ab8fee46c2804faee03c178c1eee))
* **dashboard:** keep the day band legible and name who receives the next handoff ([e923581](https://github.com/johnny4young/puntovivo/commit/e923581f6fc9686e239cdd30cdc7b1975b507a22))
* **desktop:** keep Linux updates unverified until an artifact is verified ([b825b24](https://github.com/johnny4young/puntovivo/commit/b825b2459bb487e22a1aa49ed4942a092af476c7))
* **docs:** address Centinela review on DIAN adapter comments and usted guard ([bdeaf2c](https://github.com/johnny4young/puntovivo/commit/bdeaf2c0b6f96e4abd32b38f5edd12ec031a22fd))
* **fiscal:** classify DIAN transport faults and close DIAN note gaps ([94e05e5](https://github.com/johnny4young/puntovivo/commit/94e05e50e1dad4c655104849c40f8e81033c2a93))
* **fiscal:** harden DIAN direct adapter and updater key pinning after review ([6062553](https://github.com/johnny4young/puntovivo/commit/6062553bf06bc242802da100408875604d936a28))
* **fiscal:** sign DIAN XAdES and WS-Security with real in-context C14N ([056e29a](https://github.com/johnny4young/puntovivo/commit/056e29af6800ec08ee41c96676b169b1ed91e900))
* **i18n:** keep the printer help in the usted register ([a8b5ad8](https://github.com/johnny4young/puntovivo/commit/a8b5ad87df543ce11c1da3ee0fb1df0d9d25e543))
* **i18n:** replace internal engineering terms with plain language ([fd4b19b](https://github.com/johnny4young/puntovivo/commit/fd4b19bf1a4792e6b12d32626c3dd9126d19ddfd))
* **i18n:** show product opening and edit stock notes in the operator language ([ee7e93f](https://github.com/johnny4young/puntovivo/commit/ee7e93f6af4a38393b4365c00b8b19872f1978e2))
* **i18n:** show server-written stock, cash and document notes in the operator language ([abd24d8](https://github.com/johnny4young/puntovivo/commit/abd24d81bf1e7cc45f85e5a9c9b79812600cf995))
* **inventory:** carry both valuation pools at weighted average cost ([b0d36f3](https://github.com/johnny4young/puntovivo/commit/b0d36f38d34748970f6a341020b5cd45ccdad668))
* **inventory:** keep an uncovered shortfall on the post-receipt basis ([3759afe](https://github.com/johnny4young/puntovivo/commit/3759afeac59a37ec0de0b40f031ed097ae22429a))
* **inventory:** prefill the entry cost and retitle the entry picker ([2105e61](https://github.com/johnny4young/puntovivo/commit/2105e61ed5b1987d9bc9ab1e3121dd7ac009089e))
* **inventory:** price oversold units at the receipt cost before averaging ([19f484b](https://github.com/johnny4young/puntovivo/commit/19f484b61d9d729a5e70a22498e7f90c6c9b546b))
* **inventory:** require a reason for manual stock adjustments ([5a9a84b](https://github.com/johnny4young/puntovivo/commit/5a9a84b632cfbdc6befde7d232b34b87daa81e77))
* **inventory:** show the weighted average as the catalog cost ([f186fa2](https://github.com/johnny4young/puntovivo/commit/f186fa2f8be7318ed7a9c816f5d49b5aadc58a38))
* **inventory:** weighted average valuation and safe product pricing ([095e12f](https://github.com/johnny4young/puntovivo/commit/095e12f8539ace81f6d0c358e249b08f44629430))
* **layout:** drop the retail tagline from the rail ([c3158a8](https://github.com/johnny4young/puntovivo/commit/c3158a8c500ebb819b042219d3b06e127cfb7dc2))
* **loss-prevention:** poll header alerts every minute and refresh on open ([34bdc2d](https://github.com/johnny4young/puntovivo/commit/34bdc2dbdebc4d468985f6ad7556a35653d1936d))
* **modules:** show a fresh install as its business type, not customized ([06092bb](https://github.com/johnny4young/puntovivo/commit/06092bba7c04c8d58ab6607558b501808b73c3f5))
* **money:** add configurable cash rounding, fix partial-return drift, and harden security and desktop IPC ([0d81f38](https://github.com/johnny4young/puntovivo/commit/0d81f3806e0469508f984f66498dcb0686cb67db))
* **money:** address review findings on cash rounding, audit atomicity and sync roles ([d727d65](https://github.com/johnny4young/puntovivo/commit/d727d65e55c0fe685a45888c467bd71b900e3121))
* **money:** Band 1 — cash rounding, partial-return precision, PUC 429581, RBAC/audit, and desktop IPC hardening ([6c7effd](https://github.com/johnny4young/puntovivo/commit/6c7effd8c148fe0c3376dc0b27fd6523cbb1940e))
* **orders:** keep receipt shell out of app-shell and space print columns ([d505adf](https://github.com/johnny4young/puntovivo/commit/d505adf8e8df68fb0207c1d486166c35fa5b1be7))
* **orders:** keep sync print-window opening and target unit cell in test ([641eb72](https://github.com/johnny4young/puntovivo/commit/641eb723198cb0db69d6f81eaa20e84aa00db87c))
* **orders:** make the print tests able to fail and share the print bridge ([8910e39](https://github.com/johnny4young/puntovivo/commit/8910e39393bbeb2f8e350150b4cc00aa7df0e282))
* **orders:** print the ordered unit and honor a cancelled print dialog ([0083b51](https://github.com/johnny4young/puntovivo/commit/0083b51497563de9db1b63f6ba6a925b935e032f))
* **payables:** declare the tax_amount checks in the schema and regenerate 0115 ([33fa87c](https://github.com/johnny4young/puntovivo/commit/33fa87cdf2869a940c82bc0fe4f113d6bdf6c92e))
* **payables:** mint deterministic link ids and net returns before reconciling ([5bf0e21](https://github.com/johnny4young/puntovivo/commit/5bf0e2165faecfd1970015930b70a23781e7f996))
* **payables:** offer the net kept total in the picker and harden the migration gate ([ad438f0](https://github.com/johnny4young/puntovivo/commit/ad438f02be2a75bb4ffde2c2a608f5c1da8f2076))
* **payables:** one meaning for the picker total and drop stale review wording ([d4a4263](https://github.com/johnny4young/puntovivo/commit/d4a426304e8d56a1f437911a64f91ad7c09761e0))
* **payables:** sync main, regenerate migration 0115, and address review findings ([c4fc79a](https://github.com/johnny4young/puntovivo/commit/c4fc79aa4789c5ccd3c393dd1d32a63e71d0bcba))
* **payables:** sync the consolidation links and widen invoice line costs ([2da62f4](https://github.com/johnny4young/puntovivo/commit/2da62f46c4e71688ecb9d940069e9b46c2efd6de))
* **payments:** audit transfer reorders and keep Bre-B keys as typed after review ([114570d](https://github.com/johnny4young/puntovivo/commit/114570db83bc5e2622628433ca6bffec68a86ab4))
* **payments:** keep left wallet charges honest and the store QR out of the way ([699028c](https://github.com/johnny4young/puntovivo/commit/699028ceaafdecd7e1af4f5647428dc2b507e956))
* **perf:** address review findings on shared sync store, AI budget holds and WAL close ([20d8e58](https://github.com/johnny4young/puntovivo/commit/20d8e58ebe9298bc2cec01e540e3f312547242b1))
* **pharmacy:** close review gaps in the generic hint ([603c0c3](https://github.com/johnny4young/puntovivo/commit/603c0c3a4d178eef658ab2e5904a5010d599204f))
* **pharmacy:** harden FNE custody, fractionation valuation, INVIMA import and DSAR privacy ([4cbd32d](https://github.com/johnny4young/puntovivo/commit/4cbd32dba62e142f98c56f3f94b95fd4249e2166))
* **pharmacy:** reconcile the FNE book with lot stock and close band 6B design follow-ups ([98ed1a0](https://github.com/johnny4young/puntovivo/commit/98ed1a0e835f5994b2055896a70b1d55f15ea853))
* **pharmacy:** version INVIMA profile sync, report skipped rows and scrub removed allergy audits ([c202c7a](https://github.com/johnny4young/puntovivo/commit/c202c7a025846bd98813119133d6eb9ef0af8ee1))
* pre-release clean-install QA audit (19 fixes + report & visual evidence) ([d70ecce](https://github.com/johnny4young/puntovivo/commit/d70ecce6a66ae8c35955d193faee17a46eafe8d8))
* **products:** close review gaps in the other-site stock ([5b0d5a3](https://github.com/johnny4young/puntovivo/commit/5b0d5a30deb711c022e32f6b1c3e6c041e362503))
* **products:** hide modifier recipe and serial purchase cost from non-privileged roles ([d98ea6a](https://github.com/johnny4young/puntovivo/commit/d98ea6a4d995691b7b0ba4df7b89a2d3903898e9))
* **products:** keep typed prices when the cost changes ([613990a](https://github.com/johnny4young/puntovivo/commit/613990a0491692508d9d81589f49e9d0cf7c1815))
* **products:** mirror cost into initial cost from the real cost input ([49dcc33](https://github.com/johnny4young/puntovivo/commit/49dcc3328672a032a8398450c5618d48d7a8d4a7))
* **products:** mirror cost into initial cost on a new product ([80ab1e1](https://github.com/johnny4young/puntovivo/commit/80ab1e11e6774c766c1e4948ea0b9fab6f12c5c0))
* **products:** redact bundle component cost and reach cached statements inside transactions ([632b144](https://github.com/johnny4young/puntovivo/commit/632b14488cb8242571c8099374b5dd7ca4867a36))
* **products:** redact catalog costs by role, speed up launch import and sync project status ([24c7f77](https://github.com/johnny4young/puntovivo/commit/24c7f77b13b85cdf1db7e7ecac9b4b28150c8a56))
* **products:** reject GTIN barcodes with an invalid check digit ([8d8d654](https://github.com/johnny4young/puntovivo/commit/8d8d654a8c3d5d7cb302fec9b87512b3849f18d7))
* **products:** say the margin column covers the last 30 days ([b75f5eb](https://github.com/johnny4young/puntovivo/commit/b75f5eb07ddaca5295ef77f16d4531bc3f980f88))
* **products:** value opening stock at cost when no initial cost is typed ([c082107](https://github.com/johnny4young/puntovivo/commit/c082107fa0643c1fbfac6e5aa6c12a108e644ecd))
* **purchases:** derive the attachment size limit message from the shared constant ([c34c63f](https://github.com/johnny4young/puntovivo/commit/c34c63fba2cee75117a14962154e5350da0b1bd1))
* **purchases:** drop the redundant preview caption ([37ae139](https://github.com/johnny4young/puntovivo/commit/37ae1390c6082faa6d3b5a234092026daa863072))
* **purchases:** enqueue sync on setDocument, allow blob PDF preview CSP, and harden document panel ([ffe3688](https://github.com/johnny4young/puntovivo/commit/ffe36887d7e978341226b746aa584775d2a7b23a))
* **purchases:** keep uploads and preview state safe across remounts, drop unused document indexes ([cdf838b](https://github.com/johnny4young/puntovivo/commit/cdf838b657d275065a4ad379ff3137815f9c2add))
* **purchases:** reverse voided and returned receipts at their frozen value ([93a25a9](https://github.com/johnny4young/puntovivo/commit/93a25a9ccc8817d575a3ed8945c0d796457be732))
* **purchases:** scope document panel busy state, distinguish empty files, and fill white canvas for JPEG fallback ([7fefd1f](https://github.com/johnny4young/puntovivo/commit/7fefd1fc4e9c577c84e7b56efef7354a2af7ea5b))
* **purchases:** show unit cost in the procurement picker and label cost inputs ([05d3eff](https://github.com/johnny4young/puntovivo/commit/05d3eff2e06d9b900bc252e3994c9c80935daaf9))
* **purchases:** surface document conflicts, preview in-app, audit creation ([910b6ab](https://github.com/johnny4young/puntovivo/commit/910b6ab04f07205109030bec4a176fef6c58b436))
* **purchases:** sync main post-[#527](https://github.com/johnny4young/puntovivo/issues/527), renumber migration 0116, and resolve Centinela findings ([5ee7e59](https://github.com/johnny4young/puntovivo/commit/5ee7e59092771d33f5170c7402b5afebdf508691))
* **purchases:** sync main, drop duplicate payables, and address review findings ([8f8e387](https://github.com/johnny4young/puntovivo/commit/8f8e3873bfd0c4ee431c2e53edbb201b05930c77))
* **qa:** guard printReceipt drafts and hold continue until route resolves ([aa3c591](https://github.com/johnny4young/puntovivo/commit/aa3c591f6ba23accc334c087abf7518606c536ff))
* **release:** match the usted user-menu label in the packaged smoke ([#511](https://github.com/johnny4young/puntovivo/issues/511)) ([9dae6d0](https://github.com/johnny4young/puntovivo/commit/9dae6d04ea49c3fe52214966122dddb9219aff05))
* resolve 19 pre-release clean-install QA defects across server and web ([5a468a6](https://github.com/johnny4young/puntovivo/commit/5a468a6cb8cb3c796616f0ec3146efeaa23ebe6b))
* **restaurants:** age takeaway tickets from when they were opened ([33def4c](https://github.com/johnny4young/puntovivo/commit/33def4cb8f137e7e8449bc8557a1444e1821564c))
* **restaurants:** close review gaps in modifier groups ([fb4f0fc](https://github.com/johnny4young/puntovivo/commit/fb4f0fc3f16b0f631adbc54217b32385609880c6))
* **restaurants:** close review gaps in the bill split ([40212da](https://github.com/johnny4young/puntovivo/commit/40212da13a54c1125192892e77d35b2374878829))
* **restaurants:** close review gaps in the floor summary ([760031d](https://github.com/johnny4young/puntovivo/commit/760031ddcf154697bb1ca5ebcb4bb0ecd00fae69))
* **restaurants:** close review gaps in the plate sheet ([05fe125](https://github.com/johnny4young/puntovivo/commit/05fe125577fd617eea0718d15eed5b5be5622d2a))
* **restaurants:** harden site isolation, BOM valuation, split tax parity and docs ([ae01674](https://github.com/johnny4young/puntovivo/commit/ae0167404b1f3abf0c238b6fdd002d712675db0d))
* **restaurants:** keep split tax bases aligned and print service charge on precheck ([2675fa2](https://github.com/johnny4young/puntovivo/commit/2675fa29c845c5546906214e2e9b67072ad0e043))
* **restaurants:** settle band 6A design follow-ups for splits, recipes, precheck and rounds ([c756766](https://github.com/johnny4young/puntovivo/commit/c756766f7516f5e6fc555390ff73cdbc73e507a7))
* **restaurants:** show a cashier only their own takeaway tickets ([7e7d5c1](https://github.com/johnny4young/puntovivo/commit/7e7d5c17456c6743d6a9f338604cbbe705b892d5))
* **retail:** harden bundle reversals, device revocation records and shelf labels ([e7eaa32](https://github.com/johnny4young/puntovivo/commit/e7eaa32fdf7288357951bc84e2e36d9e65e15108))
* **sales:** add a hand-typed exact code like a scan ([af34a3d](https://github.com/johnny4young/puntovivo/commit/af34a3d2aeb2f00505c8cb89c41f0c64cf251908))
* **sales:** add one unit of a fractional product from a quick key ([6be8aec](https://github.com/johnny4young/puntovivo/commit/6be8aec3e4f849e74341fb317f9f533990ca70b2))
* **sales:** close review gaps in the hardware register ([9981770](https://github.com/johnny4young/puntovivo/commit/998177056ab113125e106244608a9eed6ff1d9df))
* **sales:** close review gaps in the pharmacy register hints ([eeef16c](https://github.com/johnny4young/puntovivo/commit/eeef16c25762a8929c3ec804a3a727014ff5b6e1))
* **sales:** close review gaps in the register abono ([11c9a81](https://github.com/johnny4young/puntovivo/commit/11c9a811e49eb13ac8882d7a9ae9f9f16e718edd))
* **sales:** close review gaps in the register zones ([c4433b3](https://github.com/johnny4young/puntovivo/commit/c4433b36ecb1a8af1612311f1e2c65eddd5c2ac4))
* **sales:** close review gaps in the scale reader ([2bbe6e1](https://github.com/johnny4young/puntovivo/commit/2bbe6e1e92f0f1152d39547d20298c117c2d766b))
* **sales:** close the sales history when an exchange ticket starts ([6b6e11d](https://github.com/johnny4young/puntovivo/commit/6b6e11d0dd05d0da3a7243265ae31b4b44bf3b55))
* **sales:** derive the cash open and close totals from the denomination count ([68b89c2](https://github.com/johnny4young/puntovivo/commit/68b89c2c7eb66838de8d3e85cb8f70217d977842))
* **sales:** drop the close justification the server never stored ([1721734](https://github.com/johnny4young/puntovivo/commit/172173423af3e78c3b5641397f99f9fa82d73e99))
* **sales:** head the history number column as a sale, not an invoice ([2f4ada2](https://github.com/johnny4young/puntovivo/commit/2f4ada22ab39b34396498453f3fb8c1c8ad46d7c))
* **sales:** hold back stale transfer QRs and approval requests before the reference ([8274f7c](https://github.com/johnny4young/puntovivo/commit/8274f7cfb8dcf06b07453f436e69a9a25eff404f))
* **sales:** keep Alt+U native in product search without a unit picker ([4c30964](https://github.com/johnny4young/puntovivo/commit/4c309645f5851311cbb326b62263fe4654ba8704))
* **sales:** keep credit, split and invoice states consistent after review ([afb8c52](https://github.com/johnny4young/puntovivo/commit/afb8c52d4a34aef4d9a4eeb53ad0dc26ba8df024))
* **sales:** keep fiscal notes at the gross and refuse tenders finer than the payable unit ([5f93bd3](https://github.com/johnny4young/puntovivo/commit/5f93bd3167cb605864d4b04f99b162225cdb4cff))
* **sales:** keep keypad presets and cents honest after review ([ab58cdc](https://github.com/johnny4young/puntovivo/commit/ab58cdc3d617d6dfd9e9f4a649a6a6adc4484401))
* **sales:** keep phone checkout choices and hints honest after review ([377968c](https://github.com/johnny4young/puntovivo/commit/377968c0f305f332333c4142fd5bf19755479d73))
* **sales:** keep the camera scan honest when a camera or decoder fails ([30e20e5](https://github.com/johnny4young/puntovivo/commit/30e20e5dd0691c73587487062ba7714c9441aebf))
* **sales:** keep the cash open submit guard on the confirm button state ([9da5a81](https://github.com/johnny4young/puntovivo/commit/9da5a81e6d228a8e57962826cbb55abc135e08a5))
* **sales:** keep the cashier note when a sale is returned ([71c7d17](https://github.com/johnny4young/puntovivo/commit/71c7d17a79d19c5be10999ab951a3cf3e81159e3))
* **sales:** keep the Novedad sheet safe from scans and stacked dialogs ([3e86100](https://github.com/johnny4young/puntovivo/commit/3e861005872e163d6be17d04f48f84103868bb67))
* **sales:** keep till returns bound to the approval and the picked serials ([8bde237](https://github.com/johnny4young/puntovivo/commit/8bde2373453f6780ad96fe12053e5b3803d9d15c))
* **sales:** name the unit on cart and return lines of one product sold twice ([8a8a893](https://github.com/johnny4young/puntovivo/commit/8a8a893e3affc8f86bb7f65f336b787b7723db3b))
* **sales:** price the weighing panel like the ticket line ([52df086](https://github.com/johnny4young/puntovivo/commit/52df086d89cbbc218287cd8548916579eb2d9962))
* **sales:** read sale lines in the order they were rung up ([494149d](https://github.com/johnny4young/puntovivo/commit/494149d3fc15de90bf1c50a46704ba5791ed514c))
* **sales:** round the payable total to the currency unit ([e661c61](https://github.com/johnny4young/puntovivo/commit/e661c6162cc3a6bcad0ce98c2b96ea7051074c21))
* **sales:** round the payable total to the currency unit and record the adjustment ([ff90b8a](https://github.com/johnny4young/puntovivo/commit/ff90b8a17397c897ce4eb96d676c60caa19e81ca))
* **sales:** show and charge the rounded payable total at the till ([4c6de15](https://github.com/johnny4young/puntovivo/commit/4c6de15a9a34c54b706a05aea725e926abf028f2))
* **sales:** show the share receipt label once ([a7de487](https://github.com/johnny4young/puntovivo/commit/a7de487bc39419f211d34d907860f6df000c7672))
* **sales:** till fixes from the functional QA ([94ac931](https://github.com/johnny4young/puntovivo/commit/94ac931ab32553c665f6dd1831483f9f690d38b7))
* **sales:** wrap the payment method tiles on narrow screens ([a5b7113](https://github.com/johnny4young/puntovivo/commit/a5b711322bdb7a3b5367597937057682e5f9a7c6))
* **sequentials,e2e:** prevent cross-site prefix collisions and update Electron E2E selectors ([d52d312](https://github.com/johnny4young/puntovivo/commit/d52d312134abdab4f3ec0defbb63014817a60cc7))
* **sequentials:** refuse counter rewinds and audit catalog changes ([ecc5db2](https://github.com/johnny4young/puntovivo/commit/ecc5db2fd87fed5a6fa2bfde72149fc6d6e1a147))
* **sequentials:** refuse rewinding a counter below an issued number ([2e1a9ba](https://github.com/johnny4young/puntovivo/commit/2e1a9bae5275d5c921bb91b8ac18247bb01949ec))
* **server:** count older incidents in the business day and skip closed sites ([d245b5d](https://github.com/johnny4young/puntovivo/commit/d245b5dea7f0e95bdad757fb98a20f8eeb71bc0a))
* **server:** keep repeat till reports current and scoped to the business day ([7a7dc2a](https://github.com/johnny4young/puntovivo/commit/7a7dc2a7d1d3899a7fdf3b7240b035b2c72e6c4b))
* **server:** store till incident times as ISO instants ([96da29c](https://github.com/johnny4young/puntovivo/commit/96da29cd699c33943a80b3ac9386b9e4a9d6c9fa))
* **tables:** hide page controls when a table has no rows ([607edfe](https://github.com/johnny4young/puntovivo/commit/607edfe3d4585ac2a6dd34582a1a84f47d0f2091))
* **ui:** keep dialog backdrops dark in the dark theme ([b9ece3f](https://github.com/johnny4young/puntovivo/commit/b9ece3f0a7d531dd796c395b66f1240c21dae2fd))
* **users:** role matrix, plain copy and accessibility fixes ([a29b7a9](https://github.com/johnny4young/puntovivo/commit/a29b7a9a969431758edb9112688edf1b9a70bf17))
* **users:** show selling access only for roles the server lets sell ([d29a27d](https://github.com/johnny4young/puntovivo/commit/d29a27dabb853dfe41a6025d5f4353a26d681264))
* **ux:** address review findings on band 3 POS and a11y changes ([dec25f3](https://github.com/johnny4young/puntovivo/commit/dec25f3c2359fbed233fc1359c7ac97a28bd4e1a))
* **web:** keep register dialogs in charge of focus and scans ([bf6a657](https://github.com/johnny4young/puntovivo/commit/bf6a65751db19eb1ac554e5d6c0b569803dd8fc2))


### Rendimiento

* **runtime:** trim polling, index hot queries, and cut desktop boot memory ([7040c7a](https://github.com/johnny4young/puntovivo/commit/7040c7ad1170d8ddf1d82befb0f57e4feb35f045))


### Colaboraciones

Agradecemos a [@Andresdotdev](https://github.com/Andresdotdev) por sus contribuciones en este release:

* **orders:** print a purchase order for the supplier ([#525](https://github.com/johnny4young/puntovivo/pull/525))
* **purchases:** record the receiving document and attach its image ([#526](https://github.com/johnny4young/puntovivo/pull/526))
* **payables:** consolidate several purchases into one supplier invoice ([#527](https://github.com/johnny4young/puntovivo/pull/527))

## [1.19.0](https://github.com/johnny4young/puntovivo/compare/v1.18.1...v1.19.0) (2026-11-20)


### Features

* **dashboard:** open Hoy on the manager's day ([fc4655a](https://github.com/johnny4young/puntovivo/commit/fc4655a6b11f5ce0e8ebd85bce331245c2683c52))
* **i18n:** address users with usted across the Spanish copy ([7ac3e52](https://github.com/johnny4young/puntovivo/commit/7ac3e52cda431d9fd7286a8179c41509617ffb35))
* **products:** carry a packaging barcode and resolve it deterministically ([59d9fd6](https://github.com/johnny4young/puntovivo/commit/59d9fd615d6061f3bf3e55c7a6e0ef3d4c95c1ac))
* **sales:** let owners choose the site keys and sell them from the touch POS ([dd9cb3b](https://github.com/johnny4young/puntovivo/commit/dd9cb3bab61877d895c7431765e967a364e72af7))
* **sales:** rebuild the selling screen around the ticket, the last read and one-touch cash ([7d000e0](https://github.com/johnny4young/puntovivo/commit/7d000e07a4551af33c32b154267926bfb6348188))
* **sales:** share one-touch quick keys across a site's registers ([f3a29e3](https://github.com/johnny4young/puntovivo/commit/f3a29e3786b622e2da1e4330890577b0eafb313a))
* **sales:** show the selected unit presentation in the cart line ([49333dd](https://github.com/johnny4young/puntovivo/commit/49333dd313ba56f047e88e01e8917f1540a05b67))
* **sales:** turn the register search into one command bar ([c1413d1](https://github.com/johnny4young/puntovivo/commit/c1413d1616b666a17c431f862f1da0f429a52c59))
* **server:** operations.today summary for the manager's day ([b433727](https://github.com/johnny4young/puntovivo/commit/b433727a8018cd00b55edae6cd9c8ddf7427bab3))
* **server:** till incidents and receipt lookup for returns ([df6cda9](https://github.com/johnny4young/puntovivo/commit/df6cda966c73a88c3f1bfa01b5ccd358d3b037de))
* **ui:** adopt the v6 identity across tokens, type and mark ([0ab1384](https://github.com/johnny4young/puntovivo/commit/0ab13843651328c0586fd8de7df3085014111d65))


### Bug Fixes

* **i18n:** keep the pace toggle labels as infinitives ([6c70b6f](https://github.com/johnny4young/puntovivo/commit/6c70b6fa34c9dea33bf18e695c93e5b382a15718))
* **products:** keep a packaging barcode distinct from the product barcode ([81d047c](https://github.com/johnny4young/puntovivo/commit/81d047c0c1b0f9d6e628bbd0cc0bdbeebd46da5d))
* **sales:** keep quick keys ordered and the strip usable after review ([b264c33](https://github.com/johnny4young/puntovivo/commit/b264c335aace24b33df59b9f01fdcf3975b4ad9f))
* **sales:** keep quick-key sales on the right ticket after review ([4e72035](https://github.com/johnny4young/puntovivo/commit/4e720352cdcc1cab78ae2bb86303f903bffd9314))
* **sales:** keep the base-unit flag when a parked sale resumes ([01707e6](https://github.com/johnny4young/puntovivo/commit/01707e6f906b760062c14fb1c4bad096fe0f4ddb))
* **sales:** keep the command bar from dropping or reusing a customer by accident ([3146b9b](https://github.com/johnny4young/puntovivo/commit/3146b9b4774820e4f5138102d7b0eb2d0d5f0847))
* **sales:** keep the selling dock figures true to the ticket ([1172a01](https://github.com/johnny4young/puntovivo/commit/1172a01508d77a034c170e2bf823da20bc73fe1c))
* **sales:** keep the selling dock to one fact per place and fit narrow tickets ([bebdc37](https://github.com/johnny4young/puntovivo/commit/bebdc37241bc9cd740e97f2f8f7530ff58687139))
* **sales:** label every non-base unit in the cart line ([aec29d5](https://github.com/johnny4young/puntovivo/commit/aec29d5b896df02e4f85cdb9a7005ecc910afd05))
* **sales:** read dock state from readiness and keep resumed customers named ([534cd45](https://github.com/johnny4young/puntovivo/commit/534cd45d16b44f8e3b837b2958f2780ae084f818))
* **ui:** keep secondary text and icons readable on the v6 palette ([1d74fd5](https://github.com/johnny4young/puntovivo/commit/1d74fd5a5baced5d680c23fcec552d92b95a9a50))
* **ui:** keep the press feedback on flat buttons ([5c54c17](https://github.com/johnny4young/puntovivo/commit/5c54c1780cc0d88c56eea8ccd4335cfe99b098b2))
* **ui:** measure the dark rail in the contrast gate and drop an unused token ([98b15da](https://github.com/johnny4young/puntovivo/commit/98b15da02a6ca10f96cadb63fa973bd8380aa1ff))
* **ui:** preload the v6 boot faces and pin contrast tests to the new tokens ([550febc](https://github.com/johnny4young/puntovivo/commit/550febc04dda409677b903778b9a9f2a1b974b4b))


### Performance

* **dashboard:** load the manager day on demand and budget its chunk ([c5568fb](https://github.com/johnny4young/puntovivo/commit/c5568fb31fa073aed13023bc32f3270bc7a3f5eb))
* **sales:** resolve receipts through the sale number index ([c1ad63d](https://github.com/johnny4young/puntovivo/commit/c1ad63d1221ab2b17c657dda9c32cf9ea0c07a7d))

## [1.18.1](https://github.com/johnny4young/puntovivo/compare/v1.18.0...v1.18.1) (2026-11-15)


### Bug Fixes

* **desktop:** hold worker launches while restartAround owns the database ([4303ff3](https://github.com/johnny4young/puntovivo/commit/4303ff382a75feb838c852f8f4b61fdeb0ae5c55))
* **desktop:** keep held restarts away from the database files ([7d68f6e](https://github.com/johnny4young/puntovivo/commit/7d68f6e3762ccf6c165846d1a3f755091260d042))
* **desktop:** keep the budget gates failing what they failed before ([fb7293d](https://github.com/johnny4young/puntovivo/commit/fb7293dd81ff154c65a4a7adc27601966dd7e5b4))
* **perf:** give each budget launch its own fixture copy ([598724c](https://github.com/johnny4young/puntovivo/commit/598724c6d4cd8e5988933495d129487b6ebb8dc1))


### Performance

* **desktop:** measure every budget launch in one plugin-budget run ([1b4708b](https://github.com/johnny4young/puntovivo/commit/1b4708b3a448e3e59938f5d63572498b3654fee6))
* **desktop:** run the Electron budget gates through @electron-stagewright/plugin-budget ([8bfa834](https://github.com/johnny4young/puntovivo/commit/8bfa8349cc1cabf3e0ed25f78de090d5aebf5d2b))


### Refactors

* **desktop:** adopt the Electron Stagewright kit 0.2.0 ([1aed92b](https://github.com/johnny4young/puntovivo/commit/1aed92b60713db165125f5aca75e3638f33f3d49))
* **desktop:** drop the server worker workarounds host-supervisor 0.2 covers ([332b8d3](https://github.com/johnny4young/puntovivo/commit/332b8d3b6273fc2040307b86b51397fdfd290812))
* **desktop:** supervise the server worker with @electron-stagewright/host-supervisor ([1bfa3be](https://github.com/johnny4young/puntovivo/commit/1bfa3be6cd846883ed4691054a62bf4a4c6b473b))

## [1.18.0](https://github.com/johnny4young/puntovivo/compare/v1.17.1...v1.18.0) (2026-11-14)


### Features

* **desktop:** build backup bundles in a worker thread ([bb38d8c](https://github.com/johnny4young/puntovivo/commit/bb38d8c623ae945269140a7e8fc4c86c87333a80))
* **desktop:** cap the server worker heap and watch its memory ([525a546](https://github.com/johnny4young/puntovivo/commit/525a54669b1073156d3af0b03621a495733cbf25))
* **desktop:** restart the server worker after a crash ([ac798b1](https://github.com/johnny4young/puntovivo/commit/ac798b1bbc4a823cf15aab89e6f0382186c49f65))
* **fiscal:** DIAN numbering ranges on the server ([035c430](https://github.com/johnny4young/puntovivo/commit/035c430f93beb1d000fda755d604eceb1147e6f2))
* **fiscal:** DIAN numbering ranges screen, alerts and checkout reminders ([a27bbbe](https://github.com/johnny4young/puntovivo/commit/a27bbbe72df71342a89ac4ad31d899e23a45678c))


### Bug Fixes

* **backup:** localize the low disk space error and pin the quiet-till rules ([caf60a0](https://github.com/johnny4young/puntovivo/commit/caf60a0b5e763ba1b64e3ce2b4af593dcd5c1870))
* **backup:** size the disk check per volume and pin the cancel reason ([83bb188](https://github.com/johnny4young/puntovivo/commit/83bb188b425dd6278708a1fc98079f0eebb09a4f))
* **data-import:** name the correct NIT check digit in the fiscal profile preview ([3623e24](https://github.com/johnny4young/puntovivo/commit/3623e24275593aa7df6d6ca7c32db128bb3e39f3))
* **data-import:** validate the Colombian NIT check digit in fiscal profile imports ([1c27b6a](https://github.com/johnny4young/puntovivo/commit/1c27b6a632856572d7c7081bc3dd1d6e01c5c01c))
* **desktop:** bound the Argon2 drain of a crashed worker and refuse new hashes ([770e7ad](https://github.com/johnny4young/puntovivo/commit/770e7ade404e599a9f21d814b590475a440b4ccb))
* **desktop:** close a worker a crash restart brings up during quit ([6ff0de3](https://github.com/johnny4young/puntovivo/commit/6ff0de3e7a8b49e67bb44453ee1d0acd2222be19))
* **desktop:** drop the sync:setConfig channel nobody reads ([f7b6dbb](https://github.com/johnny4young/puntovivo/commit/f7b6dbb569653a8d8ac35f268638c1dae089b544))
* **desktop:** keep memory alerts from evicting worker crashes ([4401d56](https://github.com/johnny4young/puntovivo/commit/4401d56fb8bf5a120efe32742d4ac96de61aa125))
* **desktop:** wait for running Argon2 hashes before a crashed worker exits ([58eedfe](https://github.com/johnny4young/puntovivo/commit/58eedfe4bac53a4b66a21b91b72fa152b6e3aec4))
* **fiscal:** count business days in Colombian time and require an in-force successor ([a1e8d69](https://github.com/johnny4young/puntovivo/commit/a1e8d690919c305fde1bc183880d775384f11efc))
* **fiscal:** mirror numbering ranges in the Spanish doc and the audit log viewer ([7d9a4af](https://github.com/johnny4young/puntovivo/commit/7d9a4af60c44d9cb083109440ba4288f1d58f4af))
* **fiscal:** teach the web error allowlist the numbering range codes ([6f9885f](https://github.com/johnny4young/puntovivo/commit/6f9885f3f37e2037ad9e025c426dbcc905ebb1da))
* **fiscal:** tighten numbering alerts and the invoice offer ([36131de](https://github.com/johnny4young/puntovivo/commit/36131ded5d3499fe4c74e27454b461dd1d1b01f2))
* **perf:** harden the target-hardware harness after review ([7bddf04](https://github.com/johnny4young/puntovivo/commit/7bddf046403cd62db5059e50d6a1b3a7d821018d))
* **perf:** ignore sub-10 ms time differences in Compare-Runs ([20ce552](https://github.com/johnny4young/puntovivo/commit/20ce5528304a5ec26a6c7eaed26e0722947ba8de))
* **perf:** keep Compare-Runs from overwriting its -A and -B parameters ([ef0650a](https://github.com/johnny4young/puntovivo/commit/ef0650a96ac64464355be5880a3e8898a00709fb))
* **perf:** keep the harness thresholds intact while judging backups ([be675df](https://github.com/johnny4young/puntovivo/commit/be675df3acec801d06612bf83f29a51d8475d834))
* **perf:** measure scanner key gaps and recover missed scans in the harness ([d8bbb7e](https://github.com/johnny4young/puntovivo/commit/d8bbb7e2b8dddacaa503ecaafe56e9de152d0f1c))
* **perf:** tighten the harness after the first Windows self-test ([3db30be](https://github.com/johnny4young/puntovivo/commit/3db30be9cf68152a95d5599a8e59e7cad58e3e01))
* **peripherals:** pin receipt fallback decimals to the sale currency ([2fa6c48](https://github.com/johnny4young/puntovivo/commit/2fa6c4880d1a8d45d8f01887c698411acb93753d))
* **products:** default opening stock to the request's active site ([644f21e](https://github.com/johnny4young/puntovivo/commit/644f21efe354c739bee8f8c6646f8884c4646501))
* **products:** put opening stock at the active site ([0e8f05a](https://github.com/johnny4young/puntovivo/commit/0e8f05afb3af9d230a8fa6664dfb3bb9efd6718c))
* **release:** drop only merge-commit repeats from the changelog ([56597b7](https://github.com/johnny4young/puntovivo/commit/56597b7228406bcf63b9bb27445501bec9b2b151))
* **release:** fail the dedupe job when the branch lookup fails ([f979863](https://github.com/johnny4young/puntovivo/commit/f979863b3212f2a66f9c09ac66ea364418de29b5))
* **release:** keep breaking changes when deduping the changelog ([1b3927b](https://github.com/johnny4young/puntovivo/commit/1b3927b37d609a8273c67450b4e8830b000e3f2c))
* **release:** run the changelog dedupe when invoked through a symlinked path ([14f126e](https://github.com/johnny4young/puntovivo/commit/14f126e72c7279b6c59de52d7712754509f5034d))
* **sales:** make the DIAN reminders say what emission will do ([f37aad9](https://github.com/johnny4young/puntovivo/commit/f37aad962d04ae0dd53db01ebab86fc423fcd286))
* **sales:** show and check the active site's stock in the cart ([12f727e](https://github.com/johnny4young/puntovivo/commit/12f727e8b02610ae822c7e19102a8577ada3979d))
* **sales:** show the site's stock in the search results table ([b517c93](https://github.com/johnny4young/puntovivo/commit/b517c93149589d3b552c89055105acaeb9d2510d))
* **seed:** give demo NITs valid DIAN check digits ([09a860e](https://github.com/johnny4young/puntovivo/commit/09a860e1a5f74f325dfd97bcd1e50a51c57fd651))
* **server:** let migration 0097 run on adopted databases without app_settings ([4557352](https://github.com/johnny4young/puntovivo/commit/45573521404f6bb45ff62f43fcc78c4352cfad9b))


### Refactors

* **desktop:** share one thread type between the server and backup workers ([da95a1f](https://github.com/johnny4young/puntovivo/commit/da95a1fd0679796961e2fffe7e82123e8a9feddb))
* **fiscal:** keep CO numbering only in the resolutions table ([9814c10](https://github.com/johnny4young/puntovivo/commit/9814c10e88f2cd002b6062217cb73f4fd18bf2f6))
* **peripherals:** reuse the receipt amount formatter in the share fallback ([8160844](https://github.com/johnny4young/puntovivo/commit/81608444b02174ee8767eacd8ef7fd265ac8f329))

## [1.17.1](https://github.com/johnny4young/puntovivo/compare/v1.17.0...v1.17.1) (2026-11-11)


### Bug Fixes

* **desktop:** drain direct calls before stopping the server worker ([1c3a074](https://github.com/johnny4young/puntovivo/commit/1c3a0743b2d3c13c757036e452901f793af91575))
* **desktop:** drain direct server calls before stopping worker ([4a70c4d](https://github.com/johnny4young/puntovivo/commit/4a70c4d19af57d8091c46304360b9253b2f2aa57))
* **inventory:** keep stock searches literal ([3320e12](https://github.com/johnny4young/puntovivo/commit/3320e126b4ab64416aade3c3e4a746bcca621d9a))

## [1.17.0](https://github.com/johnny4young/puntovivo/compare/v1.16.0...v1.17.0) (2026-11-08)


### Features

* **desktop:** run the embedded server in a worker thread ([b19072f](https://github.com/johnny4young/puntovivo/commit/b19072f7d9b7642ccb672a7595eadf9e254be304))
* **pos-touch:** let the buyer ask for an electronic invoice on the touch POS ([8437e24](https://github.com/johnny4young/puntovivo/commit/8437e24bc112623ffcc650424a6f955cd3c48743))
* **sales:** issue an electronic invoice only when the buyer asks (no 5 UVT cap) ([6f5999e](https://github.com/johnny4young/puntovivo/commit/6f5999eb8b0ef1194ef5fdc35cac68c77f30bfc5))
* **sales:** issue an electronic invoice when the buyer asks for one ([27e6599](https://github.com/johnny4young/puntovivo/commit/27e6599f0840cc212929f99e3fce891420838aa8))


### Bug Fixes

* **desktop:** fail a worker stop that did not close the server ([ea550c1](https://github.com/johnny4young/puntovivo/commit/ea550c1e335eac0e3604b4576007803e2dcf9a53))
* **desktop:** show the window during the first Windows launch ([d84d4b1](https://github.com/johnny4young/puntovivo/commit/d84d4b10c48c374faebfd6e5d2fe029e8823f738))
* **pos-touch:** never carry a buyer from one ticket to the next ([01b0fbd](https://github.com/johnny4young/puntovivo/commit/01b0fbd2d3a3d3372e70317abe5f2134751a5a90))
* **sales:** ask to rescan a code that fails its check digit ([ef7de04](https://github.com/johnny4young/puntovivo/commit/ef7de04625a0d9aa804fae8947b0bf2eaa1c5a89))
* **sales:** keep the invoice buyer in step with the customer and the server rules ([ca51c3e](https://github.com/johnny4young/puntovivo/commit/ca51c3e1cf578e6c058a9c1022d2702cda467161))
* **seed:** give demo products valid EAN-13 barcodes ([fe2307b](https://github.com/johnny4young/puntovivo/commit/fe2307b266b126b626ddc05539ef4d94534a5fa3))
* **server:** end realtime streams when the server closes ([4a83724](https://github.com/johnny4young/puntovivo/commit/4a837245f5b1bd669522b0d44ab334a836ab0511))
* **server:** end realtime streams when the server closes ([4b1f442](https://github.com/johnny4young/puntovivo/commit/4b1f44250669d3a8d484ac111d0e990c311b09fd))
* **server:** refuse a realtime stream that opens after close starts ([f69c86f](https://github.com/johnny4young/puntovivo/commit/f69c86fb9a47dc2136cbc096b5e7d7e41551e234))


### Performance

* **desktop:** calibrate the main-thread gate to the in-process baseline ([f8e17bc](https://github.com/johnny4young/puntovivo/commit/f8e17bc11d974661508affc11027c3df3b27224a))
* **desktop:** gate main-thread blocking and IPC p99 under server load ([fd273d7](https://github.com/johnny4young/puntovivo/commit/fd273d7ea258e72aaed89c46e52b6f6d10599fa9))
* **desktop:** harden the main-thread gate launch and share the measurement harness ([fb624f7](https://github.com/johnny4young/puntovivo/commit/fb624f7e91247bf7f9466e37b3b657ef23e30bcc))
* **desktop:** leave room for host contention in the in-process main-thread limits ([3e4ab49](https://github.com/johnny4young/puntovivo/commit/3e4ab4983459f327fbd1fc02a97a78f85f1f5015))


### Refactors

* **desktop:** bind host operations to their own server ([2a262bc](https://github.com/johnny4young/puntovivo/commit/2a262bcce53e989fa70667746cd1df2c01438039))
* **desktop:** enforce the host contract limits next to the server ([5e072bb](https://github.com/johnny4young/puntovivo/commit/5e072bb06c1ac29156b57d759438fee705ba06ed))
* **desktop:** pair each main-recorded audit action with its resource ([815f799](https://github.com/johnny4young/puntovivo/commit/815f79910dc9ad5cecd20ba1500674bb27846ac9))
* **desktop:** reach the embedded server only through a host contract ([d90b45d](https://github.com/johnny4young/puntovivo/commit/d90b45d3e82a2f6363bcb262898004659aa8b41a))

## [1.16.0](https://github.com/johnny4young/puntovivo/compare/v1.15.6...v1.16.0) (2026-11-06)


### Features

* **auth:** recover forgotten passwords with codes or on the owner computer ([1571d10](https://github.com/johnny4young/puntovivo/commit/1571d104f4069d100f041e4f8bba496b0e76a45b))
* **company:** count only required areas as setup progress ([832f576](https://github.com/johnny4young/puntovivo/commit/832f5763e561f1a84f6fcd64046d9b89a8c61fcb))
* **company:** keep settings sections in a persistent rail ([7db73ea](https://github.com/johnny4young/puntovivo/commit/7db73eaedb35e408bf73c098078c7c6d759fc10e))
* **copilot:** ask the co-pilot from the command palette ([85f5faf](https://github.com/johnny4young/puntovivo/commit/85f5fafa3a62d0e9f030ca8ace15cad088653d77))
* **fiscal:** show fiscal readiness on the finance pages ([84f33b4](https://github.com/johnny4young/puntovivo/commit/84f33b4a7e42156bd448689e0f2d52eec5107516))
* **kds:** colour kitchen tickets by age ([7e92021](https://github.com/johnny4young/puntovivo/commit/7e92021429e109e376e0d1e5a2516b586124dfff))
* **kds:** show station load and connection in the board header ([e91dc13](https://github.com/johnny4young/puntovivo/commit/e91dc133af2cf355829dd2858698fcf065705d0d))
* **kds:** total what is still to make in a board footer ([2fa38e5](https://github.com/johnny4young/puntovivo/commit/2fa38e5bd28a478dd78a8a9406fcbbe62425be3c))
* **pos-touch:** search and page the product grid ([b0f538c](https://github.com/johnny4young/puntovivo/commit/b0f538c67019d3a8272cc16d880ff789d02bc0ab))
* **pos-touch:** show site stock and cart quantity on product tiles ([16e2f6a](https://github.com/johnny4young/puntovivo/commit/16e2f6a61cdb05166ed60018bb85c4445dfc17de))
* **products:** act on several selected products at once ([4bd6120](https://github.com/johnny4young/puntovivo/commit/4bd6120871ad2f70f661353540f2813d7ddc7b51))
* **products:** filter the catalog by category, status, low stock and margin ([5fb65f8](https://github.com/johnny4young/puntovivo/commit/5fb65f823e58606627fb3fe04ae923a8a769cd27))
* **products:** move the search index rebuild to AI settings ([97bddcf](https://github.com/johnny4young/puntovivo/commit/97bddcfc6de7a7f0be4487561a57d68278410afb))
* **reports:** turn day close readiness into a checklist with actions ([9863734](https://github.com/johnny4young/puntovivo/commit/98637344054e88a5f56526992c658a85cddd7096))
* **restaurants:** keep the waiter check and send action in reach ([6b98428](https://github.com/johnny4young/puntovivo/commit/6b98428bd8100fec57a55b8ae675e1504763f183))
* **restaurants:** open the tables page on a live floor map ([cd855c7](https://github.com/johnny4young/puntovivo/commit/cd855c7306b9e05a5fc410fbf4f0fc8611d8f2c8))
* **restaurants:** start the waiter on a table grid and unblock the empty state ([129a12a](https://github.com/johnny4young/puntovivo/commit/129a12a0356678abdc272863f485292ad31c07b4))
* **sales:** ask for the tender before the customer and the tip ([681ce3b](https://github.com/johnny4young/puntovivo/commit/681ce3b33938e4d2186bf9c84bd8ee989e67f46c))
* **sales:** compact the register cart rows ([b41b957](https://github.com/johnny4young/puntovivo/commit/b41b9571d0d23774ee2cc585fee413db9ebd9a8a))
* **sales:** find products with price and stock from the command palette ([1cf01ef](https://github.com/johnny4young/puntovivo/commit/1cf01ef1530e2b72a3e327a651f57b7dcf3a03e6))
* **sales:** fit the close register dialog on one screen ([7f71a6e](https://github.com/johnny4young/puntovivo/commit/7f71a6e457194dd9f84a225679529e89cef7ff6f))
* **sales:** give the register one command bar and one charge button ([ffd03db](https://github.com/johnny4young/puntovivo/commit/ffd03db95bea04bda17e74241cbd88561b5ad2c8))
* **sales:** keep the finished sale and its receipt in reach ([3313663](https://github.com/johnny4young/puntovivo/commit/3313663fc6d634e7685edecdb12945ec621ff0b2))
* **sales:** pin received and change next to the confirm button ([d11accf](https://github.com/johnny4young/puntovivo/commit/d11accfb81e27922ecc7effc6ab55215e0018196))
* **sales:** review suspended sales from the close dialog ([ac28b33](https://github.com/johnny4young/puntovivo/commit/ac28b33c8d998344e6bb53330e3041a750bb9537))
* **sales:** show cash movements beside the count on a supervised close ([7bcaa44](https://github.com/johnny4young/puntovivo/commit/7bcaa447a9a95365fcf4efc32c48d976b8ce64a3))
* **sales:** show what is left to cover in a split payment ([fcb19cb](https://github.com/johnny4young/puntovivo/commit/fcb19cb8252b97f7e68408c7769bf7839b5c3bee))
* **sales:** suggest quick keys from what sold this week ([2c4ce45](https://github.com/johnny4young/puntovivo/commit/2c4ce459da661f31a088508dc2db7b84389fbd35))
* **shell:** keep the page title once, in the header ([8682c9d](https://github.com/johnny4young/puntovivo/commit/8682c9d8add04a4e496bd56f78e3ded4ac52f767))
* **shell:** show sync conflicts as a header status ([9d140c6](https://github.com/johnny4young/puntovivo/commit/9d140c6507b69325e33d2deda9cecc6b4197e407))


### Bug Fixes

* **auth:** flag a missing recovery code in the header instead of a blocking prompt ([35fd329](https://github.com/johnny4young/puntovivo/commit/35fd3293c5f6903def8e2f69facac4254732cf50))
* **auth:** retry a failed timing equalizer hash and warm one at a time ([1fe7bbe](https://github.com/johnny4young/puntovivo/commit/1fe7bbef3311f1e1b1cb9c49762dd9093972a889))
* **cash:** keep movements out of a blind close and honor the setting ([677d949](https://github.com/johnny4young/puntovivo/commit/677d9497ae732543d8d4af552811df7851a70296))
* **company:** do not repeat optional on guided areas ([12005fb](https://github.com/johnny4young/puntovivo/commit/12005fbd1f89175fb042cfaac539b0d2c857fa72))
* **company:** let the settings rail scroll on short screens ([20f6a18](https://github.com/johnny4young/puntovivo/commit/20f6a18460046405256d3bcbae99755a206d7864))
* **db:** find idle gaps between renderer polls and log skipped tables honestly ([e68c102](https://github.com/johnny4young/puntovivo/commit/e68c102a35947205de5936eb3c3e5184aba152f2))
* **desktop:** address review findings on the async safeStorage migration ([9ae17ea](https://github.com/johnny4young/puntovivo/commit/9ae17ea2cf9bb054120e194a43c1a7ea8a7af276))
* **desktop:** don't seal on Windows before the OS key is saved ([207457a](https://github.com/johnny4young/puntovivo/commit/207457acc4c779d6b6d1c2478454ff6ad713299f))
* **desktop:** seal with the async safeStorage API before Electron 46 ([b655500](https://github.com/johnny4young/puntovivo/commit/b655500c7661734233b8e417ab847227c4655a53))
* **desktop:** size the GPU and total memory ceilings for runner GPU launches ([527a890](https://github.com/johnny4young/puntovivo/commit/527a890167bf814718b89d88e6db4c1e85d10f11))
* **fiscal:** count every document that needs attention ([f9ba94b](https://github.com/johnny4young/puntovivo/commit/f9ba94be63dd881365e11743aa980d1355a4ee0a))
* **inventory:** group digits in the recent flow card ([87fe61f](https://github.com/johnny4young/puntovivo/commit/87fe61f3e6fe6fa0fbc085e245caa349b992f51d))
* **inventory:** keep outbound movements negative and clarify the page ([d3d1e03](https://github.com/johnny4young/puntovivo/commit/d3d1e030c660290d0fd6b8498dbed5ea53365359))
* **inventory:** stop reseeding the whole catalog on every sale ([0629a30](https://github.com/johnny4young/puntovivo/commit/0629a3076cd9e2b2406f9b4e16833d0d5940bd45))
* **kds:** say the unit next to each production total ([2126390](https://github.com/johnny4young/puntovivo/commit/2126390193805f63fdba703365c4dde9b57b16bc))
* **perf:** fail the audit-chain gate on time budgets and test failures ([78caf9c](https://github.com/johnny4young/puntovivo/commit/78caf9cea456bf705e6db02ace3a31cc9fef5f0c))
* **perf:** name the host and the growing component in the audit-chain gate ([642559d](https://github.com/johnny4young/puntovivo/commit/642559d83a7e2310519dffcd2a2732da34cf89d0))
* **perf:** settle the heap before the audit-chain RSS baseline ([b87c7fe](https://github.com/johnny4young/puntovivo/commit/b87c7feaf606f238a4dcc554a5bedadbe1a10f9c))
* **pos-touch:** adjust the catalog page during render ([cc55b9a](https://github.com/johnny4young/puntovivo/commit/cc55b9a39d1bccc5f0a4e9e7f229a12ec0e1c274))
* **pos-touch:** follow the catalog when it shrinks under an open page ([b29bbeb](https://github.com/johnny4young/puntovivo/commit/b29bbebffb2e71fee8a308e15b5facda32b3052f))
* **pos-touch:** keep the charge action in view at any scroll position ([c039ebd](https://github.com/johnny4young/puntovivo/commit/c039ebd1e6b38bbc27551048fd0e70db4704f655))
* **pos-touch:** reset the catalog scroll without scrollTo ([b2f4e22](https://github.com/johnny4young/puntovivo/commit/b2f4e225dc3ea291e2d0dd7ef7a2a4fceddcaa2b))
* **pos-touch:** restore the cart as a right rail ([504893a](https://github.com/johnny4young/puntovivo/commit/504893a7c4104e669c26328fd260cc4ac973bf0d))
* **products:** forget the selection when the list changes and skip variant parents ([57a5884](https://github.com/johnny4young/puntovivo/commit/57a5884c482b6d7c71b75262e6fd28432994011b))
* **products:** leave refunds out of top sellers and count base units ([888ae76](https://github.com/johnny4young/puntovivo/commit/888ae761b4c7b490e5a604db58477f167374a04f))
* **reports:** keep day close links usable and label the net difference ([91c3949](https://github.com/johnny4young/puntovivo/commit/91c3949d270ea43ffa2343ef1cfbb496ef24d994))
* **restaurants:** keep the waiter's modifiers and explain the empty state to every role ([114f343](https://github.com/johnny4young/puntovivo/commit/114f343651572cc6358a841dad492fc9fd99e95f))
* **sales:** announce the close difference without a status role ([bf40e9f](https://github.com/johnny4young/puntovivo/commit/bf40e9ff8518773d9de799b8b1a6b33206dc2767))
* **sales:** apply the hub gate to the close register shortcut ([594b665](https://github.com/johnny4young/puntovivo/commit/594b6659181801299d6b292a1d4655c5d4b43d92))
* **sales:** keep the active ticket in view and update the guidance journey ([eae0883](https://github.com/johnny4young/puntovivo/commit/eae0883d0e2e438845d950334682404670fe037d))
* **sales:** keep the close totals a valid definition list ([5a027e0](https://github.com/johnny4young/puntovivo/commit/5a027e062e9efc4026e69910e936fc60df3c2e66))
* **sales:** keep the movement read working on old signed rows ([54edc27](https://github.com/johnny4young/puntovivo/commit/54edc27fecd76140baaecb1d7957baa782ff7486))
* **sales:** return to the close form however the suspended review ends ([2012a5f](https://github.com/johnny4young/puntovivo/commit/2012a5f695e4a51f111165d348390df04961fb06))
* **sales:** return to the scanner after dismissing the sale strip ([61c8a9f](https://github.com/johnny4young/puntovivo/commit/61c8a9f158ab1d5b8957ab60600cc9e1ab1e3d41))
* **sales:** sell the chosen palette product by barcode and refresh the co-pilot question ([2d79849](https://github.com/johnny4young/puntovivo/commit/2d7984947db73e62840202fc77e5ae2b1bdbe35d))
* **sales:** stop a charge click from preparing exact cash ([7a11302](https://github.com/johnny4young/puntovivo/commit/7a113028b23acaa9c68dba97628262ecf08829da))
* **sales:** stop leading the phone bar with closing the register ([d13a934](https://github.com/johnny4young/puntovivo/commit/d13a9346b84d80b053c6b2dbc96db6913778b7ef))
* **server:** let close wait for the running Argon2 warm-up ([49bf9f2](https://github.com/johnny4young/puntovivo/commit/49bf9f23041ccb1559e92819999d4ec36c5490b7))
* **server:** stop the global rate limit from throttling the local cashier ([ead938d](https://github.com/johnny4young/puntovivo/commit/ead938def27085a8d27e1b2cf0b9124f77a05bb1))
* **shell:** use a deep blue primary and active nav in dark mode ([f9e126e](https://github.com/johnny4young/puntovivo/commit/f9e126edd4f1cb918b6c2af299a5d5403ac64c27))
* **web:** format counts and percentages in the tenant locale ([584cc80](https://github.com/johnny4young/puntovivo/commit/584cc80b699539e82275ecb6c11dd11d0d6e401b))
* **web:** keep visible header button text in the accessible name ([e1bd9cc](https://github.com/johnny4young/puntovivo/commit/e1bd9ccd6286059dff9bf500962e712f79fc2786))
* **web:** keep visible select text in the accessible name ([26a1cf6](https://github.com/johnny4young/puntovivo/commit/26a1cf659b44cd5a00848efbc7ddb0f68fa7822b))
* **web:** remove the left accent bars from the interface ([ffcbe70](https://github.com/johnny4young/puntovivo/commit/ffcbe701f1a69a8ab3d10d4d638ea6074adbafab))
* **web:** stop closed dialogs staying in memory through the toast provider ([e9c28c4](https://github.com/johnny4young/puntovivo/commit/e9c28c4663313b3383ec5fb03eb8367f3a10cf00))
* **web:** translate the role in the header account button ([3e79318](https://github.com/johnny4young/puntovivo/commit/3e793189f3996ba1300332cb9f8f57f3748485b9))


### Performance

* **auth:** warm the Argon2 timing equalizers after the server listens ([ef11390](https://github.com/johnny4young/puntovivo/commit/ef113909f608f9c53a59f9aca45b74485f8ba240))
* **db:** gather SQLite planner statistics while the server is idle ([044b1d3](https://github.com/johnny4young/puntovivo/commit/044b1d3448c47afcd6c2b5ce6cef7d710ef15624))
* **desktop:** budget GPU, utility and total Electron memory ([93c0c73](https://github.com/johnny4young/puntovivo/commit/93c0c73255a84d60f43fa142192c59d754ed046d))
* **desktop:** calibrate the utility ceiling on the Linux runner ([a5ca7d0](https://github.com/johnny4young/puntovivo/commit/a5ca7d05a2831b0988127c2c21a1a70f0a7bfc63))
* **desktop:** enable the V8 code cache for the packaged renderer scheme ([9ab5448](https://github.com/johnny4young/puntovivo/commit/9ab5448f28f64091eb8b5de341cfb283bb3eab70))
* **desktop:** list in-budget processes when the memory gate fails ([ffe3603](https://github.com/johnny4young/puntovivo/commit/ffe36030ffe192ef76362bde5f84d68d0bacc784))
* **inventory:** set the sale catalog p95 from the first hosted run ([05ee428](https://github.com/johnny4young/puntovivo/commit/05ee428881b365d179ae4cc610f6754b2ac90f72))
* **sales:** keep the Lighthouse gate clear of the floor on slow runners ([e92d1ac](https://github.com/johnny4young/puntovivo/commit/e92d1ac7487a24d42f68cd862a30ad011093a3ef))
* **sales:** load the wider catalog only for the favorites editor ([d90a0e2](https://github.com/johnny4young/puntovivo/commit/d90a0e21a34a9fa3ca10c2653ebd1506f80b626a))
* **sales:** read tenant settings and locale once per sale ([4b959bb](https://github.com/johnny4young/puntovivo/commit/4b959bbed2ca1580f7ebec919fc1a7f6edf4aacb))
* **sales:** stop forcing layout while the register commits ([b88f790](https://github.com/johnny4young/puntovivo/commit/b88f790049e8839c6b8592cf81cb56b7f7b82db2))
* **web:** merge route icons into one chunk ([a11f874](https://github.com/johnny4young/puntovivo/commit/a11f8740364c3e0a21ee7abfdb4f6250304d0ac4))
* **web:** paint panels without backdrop blur on modest hardware ([db820cc](https://github.com/johnny4young/puntovivo/commit/db820cc4cc170fceb120a62eec4d352eae300476))


### Refactors

* **inventory:** import the movement delta from its own module ([dacb19a](https://github.com/johnny4young/puntovivo/commit/dacb19a37bc655a7d007510cf9699c09f763c817))
* **inventory:** keep the movement delta out of the export chunk ([c49d312](https://github.com/johnny4young/puntovivo/commit/c49d312cd0f7ffdfc236c0959369f0b64a6d9455))
* **kds:** keep the production totals private to the footer ([bae9c33](https://github.com/johnny4young/puntovivo/commit/bae9c3380b388cda89ad380fd7caee10c9d81555))
* **products:** keep filter constants out of the component file ([603e17a](https://github.com/johnny4young/puntovivo/commit/603e17a06af9266cb62bf6abf1c9dae917090642))
* **products:** share the search index rebuild with the drift banner ([6a47171](https://github.com/johnny4young/puntovivo/commit/6a47171eb98045581c08e7e524a7c64bb075b0e6))
* **sales:** let the hidden attribute alone collapse cart line details ([71cc28c](https://github.com/johnny4young/puntovivo/commit/71cc28c536a37bfca70b4299b74270efcf58dd68))
* **web:** cache percent formatters and share the report helper ([5cb1543](https://github.com/johnny4young/puntovivo/commit/5cb154324ff58c617d4be03605cfba0e1000ac1f))

## [1.15.6](https://github.com/johnny4young/puntovivo/compare/v1.15.5...v1.15.6) (2026-10-29)


### Bug Fixes

* **inventory:** align stock search with filtered totals ([#361](https://github.com/johnny4young/puntovivo/issues/361)) ([7e777c6](https://github.com/johnny4young/puntovivo/commit/7e777c616ece17e2572fdc5487b68775dc6f8550))
* **quotations:** search the full catalog and retain selected lines ([#364](https://github.com/johnny4young/puntovivo/issues/364)) ([2540bf2](https://github.com/johnny4young/puntovivo/commit/2540bf2e774a86a4d8f44d6e8d88a99bdf4707d4))
* **sales:** resolve saved favorites outside the first catalog page ([#363](https://github.com/johnny4young/puntovivo/issues/363)) ([88384e8](https://github.com/johnny4young/puntovivo/commit/88384e8884d89ca4cf593529c81ecf903f10f833))

## [1.15.5](https://github.com/johnny4young/puntovivo/compare/v1.15.4...v1.15.5) (2026-10-26)


### Bug Fixes

* **setup:** make the bilingual source setup reproducible ([#358](https://github.com/johnny4young/puntovivo/issues/358)) ([5180002](https://github.com/johnny4young/puntovivo/commit/51800028287b25dcaad5bf9b347326f7707831d0))

## [1.15.4](https://github.com/johnny4young/puntovivo/compare/v1.15.3...v1.15.4) (2026-10-25)


### Bug Fixes

* **a11y:** keep focus on a confirmation while its request runs ([#350](https://github.com/johnny4young/puntovivo/issues/350)) ([199b5d4](https://github.com/johnny4young/puntovivo/commit/199b5d46849093d24bfbb19fa8a81b40ef898312))
* **a11y:** render dialog-time toasts inside the active dialog ([#348](https://github.com/johnny4young/puntovivo/issues/348)) ([b5778f7](https://github.com/johnny4young/puntovivo/commit/b5778f73c293e2bbf5712d75384a8473a246a640))
* **catalog:** commit catalog mutations with their sync intents ([#346](https://github.com/johnny4young/puntovivo/issues/346)) ([06f83e5](https://github.com/johnny4young/puntovivo/commit/06f83e5e5864ad63dc257ba82c7b6b76d9aca8e6))
* **catalog:** refresh every read that joins a renamed catalog name ([#351](https://github.com/johnny4young/puntovivo/issues/351)) ([ba7ded1](https://github.com/johnny4young/puntovivo/commit/ba7ded1651e0d7980302d762e5668e84773c6c1f))
* **products:** make deactivation atomic, idempotent and version-safe ([#343](https://github.com/johnny4young/puntovivo/issues/343)) ([0c5c158](https://github.com/johnny4young/puntovivo/commit/0c5c158660dd06bb7e36928b4c1f267d38a6a1be))
* **products:** paginate server-backed catalog results ([#356](https://github.com/johnny4young/puntovivo/issues/356)) ([831aa74](https://github.com/johnny4young/puntovivo/commit/831aa7475a9a1553155c8e8932af27f178b77bc0))
* **products:** return focus to the row action that opened a dialog ([#349](https://github.com/johnny4young/puntovivo/issues/349)) ([e9a3731](https://github.com/johnny4young/puntovivo/commit/e9a3731f5addce30d99892f334064d39796b171b))
* **web:** route fire-and-forget mutation failures to onError ([#347](https://github.com/johnny4young/puntovivo/issues/347)) ([c797f9f](https://github.com/johnny4young/puntovivo/commit/c797f9f4f954d484e04c8c6365e0772ef7760d53))


### Performance

* **products:** mount the product editor only when it is opened ([#352](https://github.com/johnny4young/puntovivo/issues/352)) ([b096890](https://github.com/johnny4young/puntovivo/commit/b096890d8d645cd53e618e01abd19c585292d18d))

## [1.15.3](https://github.com/johnny4young/puntovivo/compare/v1.15.2...v1.15.3) (2026-10-19)


### Bug Fixes

* **kds:** follow the active theme instead of inverting it ([3387c40](https://github.com/johnny4young/puntovivo/commit/3387c40fe4990c8a1d696d9fc6b6a5111d23a056))
* **sales:** make cash close panels legible in dark mode ([c55e527](https://github.com/johnny4young/puntovivo/commit/c55e5278c8fe68192b6666a22ccfd1dd0ff06fb3))

## [1.15.2](https://github.com/johnny4young/puntovivo/compare/v1.15.1...v1.15.2) (2026-10-16)


### Bug Fixes

* **ci:** validate fix branch stack foundations ([b2dd220](https://github.com/johnny4young/puntovivo/commit/b2dd220112f4968d248c5090a3d8ad8e3261cc20))
* **desktop:** harden embedded auth adapter and receipt label contract ([565666e](https://github.com/johnny4young/puntovivo/commit/565666e02d88e086c8dc539de1dca827865529b9))
* **desktop:** preserve cash receipts and renewable local sessions ([c3a7564](https://github.com/johnny4young/puntovivo/commit/c3a75646f3bdb8f9009c368580a63e6add577759))
* **desktop:** renew embedded auth only on expiry and localize fallback receipts ([d41b975](https://github.com/johnny4young/puntovivo/commit/d41b975f88816a40331256ea39876d730b909a52))
* **docs:** accept valid link and heading forms in the translation checker ([ab50c7e](https://github.com/johnny4young/puntovivo/commit/ab50c7e422b2aebe90abd58a244e3be58b0f0549))
* **onboarding:** restore readable setup and readiness flows ([70f0b1e](https://github.com/johnny4young/puntovivo/commit/70f0b1e2877761372e95c31d58a23c437f2485c5))
* **printing:** address review findings on printer setup ([1677c03](https://github.com/johnny4young/puntovivo/commit/1677c038d46b3c87d244858153ec0ebb9c84618f))
* **printing:** discard tests after connection changes ([32e781a](https://github.com/johnny4young/puntovivo/commit/32e781a1e277fb28211abfcd677fc2e119f55c46))
* **printing:** fit thermal receipts and enable system auto-print ([dc63013](https://github.com/johnny4young/puntovivo/commit/dc63013b20952ee043d4efdfcd17871c1b845856))
* **printing:** fit thermal receipts and prevent duplicate fallback prints ([0f11a67](https://github.com/johnny4young/puntovivo/commit/0f11a674609d0d1a9eccb66c5c68b04d2e90f99e))
* **printing:** keep ESC/POS padding and label stacked thermal cells ([f83ebad](https://github.com/johnny4young/puntovivo/commit/f83ebad3534a551a3bb2c0902b077ad4f6042f1d))
* **printing:** retain ESC/POS retry without HTML fallback ([b9db420](https://github.com/johnny4young/puntovivo/commit/b9db420232affc5248cc9a24ff19799bf002271d))
* **printing:** validate connections and select system printers ([0358f0c](https://github.com/johnny4young/puntovivo/commit/0358f0c24635c9d32303ab98cdede044077563d8))
* **sales:** give audited reprints their own copy and explain cancellation ([2b62f2f](https://github.com/johnny4young/puntovivo/commit/2b62f2f7844c37466f6a5f0f3a7f9be5df0320f7))


### Performance

* **printing:** defer connection forms and isolate device copy ([ce555fe](https://github.com/johnny4young/puntovivo/commit/ce555fe5b6593d70af37ce825af5765925062f95))


### Refactors

* **onboarding:** share language revalidation and tighten readiness contract ([fc6ddd2](https://github.com/johnny4young/puntovivo/commit/fc6ddd2d880fb25d8f503b2d334b10164add65f3))

## [1.15.1](https://github.com/johnny4young/puntovivo/compare/v1.15.0...v1.15.1) (2026-10-14)


### Bug Fixes

* **fiscal:** address review of the CUDE change ([7095080](https://github.com/johnny4young/puntovivo/commit/70950802d86b03c3ab66a6ec13d9df1b5842cd4c))
* **fiscal:** key the Colombian POS documento equivalente by CUDE ([474fbea](https://github.com/johnny4young/puntovivo/commit/474fbea15dd71823481baad30f064ba9de39fd1c))

## [1.15.0](https://github.com/johnny4young/puntovivo/compare/v1.14.4...v1.15.0) (2026-10-09)


### Features

* **payments:** require human review for AI reconciliation proposals ([7989c06](https://github.com/johnny4young/puntovivo/commit/7989c06faab655b4705c9014d5c16ca56d8185a1))
* **payments:** require human review of AI reconciliation proposals ([06f63e0](https://github.com/johnny4young/puntovivo/commit/06f63e045ef515ff9d6f3d65ff980fa3ae9c6fe2))


### Bug Fixes

* **ai:** admit active Textract invoice OCR against tenant budget ([46495c8](https://github.com/johnny4young/puntovivo/commit/46495c833fd97201d3adb5c34d5a6ea260be23a1))
* **ai:** admit legacy invoice vision calls against tenant budget ([0ef2169](https://github.com/johnny4young/puntovivo/commit/0ef216952ddc74f3be001ca1fa1df6f5a9450d7d))
* **ai:** admit Textract invoice OCR against tenant budget ([7bece42](https://github.com/johnny4young/puntovivo/commit/7bece42d36930d60a58f1db6c2de7b962880fdb6))
* **ai:** align Copilot admission with the reservation kernel contract ([1966bf5](https://github.com/johnny4young/puntovivo/commit/1966bf5752c4abb03f594c1d2e21e0ac93f4e2d7))
* **ai:** align copilot analytics and quota scope ([adc2de7](https://github.com/johnny4young/puntovivo/commit/adc2de7eef36725827cd4c8e270343bf3cec1dac))
* **ai:** align Copilot analytics and quota scope (P14a) ([4a8ef2c](https://github.com/johnny4young/puntovivo/commit/4a8ef2ce5283a5a3d93d1096a002a1fba6a3b894))
* **ai:** bound untrusted provider diagnostics ([178f92e](https://github.com/johnny4young/puntovivo/commit/178f92ee906d27e65bec43ec1a6964adf0294773))
* **ai:** cancel provider calls on HTTP disconnect ([3fb31fb](https://github.com/johnny4young/puntovivo/commit/3fb31fb7f3a97cb2952d74ae5281a2da8213ed92))
* **ai:** close comma-join and quoted-identifier gaps in model analytics SQL ([47d42c9](https://github.com/johnny4young/puntovivo/commit/47d42c9417b2cbfbb79daeb7a649bfd26e6fe5a9))
* **ai:** close single-quoted and parenthesized Copilot SQL sources ([708609d](https://github.com/johnny4young/puntovivo/commit/708609d08d80c79beba6630ded20456c9a4b9480))
* **ai:** compose reservation history and protect unknown costs ([f44b92d](https://github.com/johnny4young/puntovivo/commit/f44b92d057056a44a0620a641a02a03975c46c24))
* **ai:** compose scope migration and fence stale results ([6d695b5](https://github.com/johnny4young/puntovivo/commit/6d695b5688c1dfe1618a3f7e289a1d7df711c744))
* **ai:** drive AI admission aborts from the tRPC request signal ([868a635](https://github.com/johnny4young/puntovivo/commit/868a6359940267f57be49cc1bee2147f59c986a7))
* **ai:** expose executed query evidence without model conclusions ([92d1971](https://github.com/johnny4young/puntovivo/commit/92d1971a520c276fa1179ce737d9b41fe2e263f5))
* **ai:** expose executed SQL without generated conclusions ([948b23f](https://github.com/johnny4young/puntovivo/commit/948b23fd1f28a9dd33079f7ce86630a9da1dc1ad))
* **ai:** keep billed Copilot steps and partial usage out of free settlements ([b364b1d](https://github.com/johnny4young/puntovivo/commit/b364b1ded6dd79d69937e5460af98d7b3cc3ae72))
* **ai:** keep PDF preflight failures diagnosable and out of the installer ([c180911](https://github.com/johnny4young/puntovivo/commit/c180911457ce10b7906dd069ab9edd6b8a40bc52))
* **ai:** log a bounded summary of payment tie-break provider failures ([f203f0e](https://github.com/johnny4young/puntovivo/commit/f203f0e4e5796521527d7e0296ee408752072d31))
* **ai:** log bounded provider failure summaries from every AI service ([5befb4d](https://github.com/johnny4young/puntovivo/commit/5befb4d2bb956a5721e270df748d40177ee73b12))
* **ai:** log provider preparation failures before admission ([d490f67](https://github.com/johnny4young/puntovivo/commit/d490f6721d4b5dbe0ba4b7913a2b4967f0f49a26))
* **ai:** make budget denials and settlement failures diagnosable ([858d85c](https://github.com/johnny4young/puntovivo/commit/858d85ce777723a6d5785ee61f2a460419b6a0b9))
* **ai:** make HTTP disconnect admission-only and report it as a client close ([a25384d](https://github.com/johnny4young/puntovivo/commit/a25384d2604957d4e7a1b4861c3a0076f19e216b))
* **ai:** make invoice OCR confirmation atomic and idempotent ([cebd2ca](https://github.com/johnny4young/puntovivo/commit/cebd2ca89d9c58f63d852e05ee7d18e926bfdb04))
* **ai:** preflight invoice PDFs before Textract dispatch ([bb9205c](https://github.com/johnny4young/puntovivo/commit/bb9205c346adf9f9b0983704848787e8ee295e55))
* **ai:** protect copilot identities before provider analytics ([4d3317b](https://github.com/johnny4young/puntovivo/commit/4d3317baaacd0cc7f6356985a61affdb3af227d3))
* **ai:** recheck Copilot site quota during admission ([57f0ecd](https://github.com/johnny4young/puntovivo/commit/57f0ecdc089fd4a332a07de2b6587d22b8f9e1e2))
* **ai:** record the payment proposal migration when stamping Copilot scope ([8e112b2](https://github.com/johnny4young/puntovivo/commit/8e112b22bb98a4229f509c0abd4fa5365d5960b1))
* **ai:** redact provider diagnostics from client errors ([0573f13](https://github.com/johnny4young/puntovivo/commit/0573f13ac5656a013d54ad035df77784ea82efb4))
* **ai:** release local Ollama vision failures and prepare before admission ([9fa4223](https://github.com/johnny4young/puntovivo/commit/9fa422304eb1b2b93055daf930ad79230b0af893))
* **ai:** release proven-unbilled failures and make budget holds recoverable ([fbd7693](https://github.com/johnny4young/puntovivo/commit/fbd76935c65a6f37397d5fa02b1b95c4f2544554))
* **ai:** release Textract rejections and make the disconnect admission-only ([8a8a5a7](https://github.com/johnny4young/puntovivo/commit/8a8a5a7816acf44134d235086d61bec288b3c6ae))
* **ai:** release unbilled Textract rejections and settle them through the shared wrapper ([79d98db](https://github.com/johnny4young/puntovivo/commit/79d98dbed85b13e66995dd7cc43b3cd9d1ec5436))
* **ai:** report cancelled PDF preflight as a client close and harden parsing ([352f32d](https://github.com/johnny4young/puntovivo/commit/352f32d4e39fdc4d80316265ceec1eb23c62a00a))
* **ai:** reserve budget for generic completions (P14b1) ([1a18080](https://github.com/johnny4young/puntovivo/commit/1a18080a1bdb1f52427547e8ad0484f6efbbcb36))
* **ai:** reserve Copilot budget before provider calls ([37e711f](https://github.com/johnny4young/puntovivo/commit/37e711f46b7f4a8b4e1bae77834582f973581df1))
* **ai:** reserve monthly budget before generic completions ([fc644f3](https://github.com/johnny4young/puntovivo/commit/fc644f34ef6d50b52c3432eafe3e91e52aefb255))
* **ai:** reserve voice transcription budget before dispatch ([c6fff6d](https://github.com/johnny4young/puntovivo/commit/c6fff6d39f11040721aee508bef9ea64f85936a3))
* **ai:** sanitize reservation audit failures without releasing holds ([b7ef001](https://github.com/johnny4young/puntovivo/commit/b7ef001acab7d128a80fcb7003816687f55c801d))
* **ai:** settle invoice OCR through one validated settlement path ([996e8b4](https://github.com/johnny4young/puntovivo/commit/996e8b47e7a10fb15a5270b5ffd4fb78c19a176c))
* **ai:** settle legacy vision extraction by what each failure proves ([fc59f85](https://github.com/johnny4young/puntovivo/commit/fc59f85e4cbe1299f9654c9dfb50eb32b6a3f60a))
* **ai:** settle voice transcription by what each failure proves ([4cd72b4](https://github.com/johnny4young/puntovivo/commit/4cd72b4ce396cdb5d49cc13f5e759f6d0813a5fa))
* **ai:** settle voice transcription through the shared logging wrapper ([cc8b817](https://github.com/johnny4young/puntovivo/commit/cc8b81708d0db20088b8ff96df3b7bf6a4191d7a))
* **auth:** bind CSRF proofs to live refresh families ([e416721](https://github.com/johnny4young/puntovivo/commit/e41672164131e9da892058dad3ab48969f7de2fb))
* **ci:** cover isolated web E2E gate in path filters ([7723d14](https://github.com/johnny4young/puntovivo/commit/7723d14665d5e6c48ec826fac83d56e06fa531c8))
* **ci:** validate stacks based on dependency branches ([b036205](https://github.com/johnny4young/puntovivo/commit/b03620504583d4f08b135a31b0ab6b409acb31bf))
* **ci:** validate stacks based on dependency branches ([f1cd550](https://github.com/johnny4young/puntovivo/commit/f1cd55064e854018394ac022f4d9dbe8081736da))
* **ci:** validate stacks based on dependency branches ([3c15cde](https://github.com/johnny4young/puntovivo/commit/3c15cde1d6d4c5060717d30efdc98547954e0efc))
* **ci:** validate stacks based on dependency branches ([d409ba7](https://github.com/johnny4young/puntovivo/commit/d409ba79e259c18db380a7e7b5aa085a1db44ee0))
* **company:** align setup guide progress with six steps ([9a06f5c](https://github.com/johnny4young/puntovivo/commit/9a06f5c1cea973d932aa2521342d33796ff42999))
* **company:** keep failed discount saves out of the crash pipeline ([104040e](https://github.com/johnny4young/puntovivo/commit/104040e9ad9eec6d5c58ad7191ef51f0c52c587a))
* **company:** restore expiry discount editor access ([a5f5b36](https://github.com/johnny4young/puntovivo/commit/a5f5b36c1ba9b671fd1a93adfc80a271bd86f0e7))
* **contrast:** fail closed for both theme token measurements ([313e374](https://github.com/johnny4young/puntovivo/commit/313e37482b6c3f84117070ef3412b486af51976e))
* **contrast:** measure the cascaded light and dark themes ([827b6a8](https://github.com/johnny4young/puntovivo/commit/827b6a84a47109b3f69229d10da2ea040fc586f5))
* **contrast:** reject unmeasurable light and dark theme tokens ([0e39166](https://github.com/johnny4young/puntovivo/commit/0e391668ac5f450edb2ea71bcbe11604ff854644))
* **copilot:** require query evidence for responses ([230b28a](https://github.com/johnny4young/puntovivo/commit/230b28aa691a5aad4a6ae92765d7567209c58e6e))
* **dashboard:** align reporting with tenant calendar days ([9ec236e](https://github.com/johnny4young/puntovivo/commit/9ec236e79f7542f3eee539a049238332235bb5c4))
* **dashboard:** preserve calendar dates in revenue labels ([288992c](https://github.com/johnny4young/puntovivo/commit/288992ce1d7cdbeb74fe2b140b6eba23c008669c))
* **dashboard:** report using the tenant business calendar ([b4b0dba](https://github.com/johnny4young/puntovivo/commit/b4b0dbac200d74d1811f17bc143542b95fdecacd))
* **deps:** drop the http-cache-semantics floor where the graph no longer has it ([07647b5](https://github.com/johnny4young/puntovivo/commit/07647b51b0b9db73b37ef4a2e5dce73c90b83139))
* **desktop:** align outbox guard and docs with the removed raw bridge ([26cfedc](https://github.com/johnny4young/puntovivo/commit/26cfedc60dd7dbc1e1dbfe0edefaf5084244ab47))
* **desktop:** remove unused raw database IPC capabilities ([71808dd](https://github.com/johnny4young/puntovivo/commit/71808ddf49b3ef9605bd964b2f7e66296d7139a3))
* **desktop:** repair the Hub CSRF companion before staff handoff and logout ([5e16225](https://github.com/johnny4young/puntovivo/commit/5e162257ee56e09f8cd4b4eec15d1e234a063b25))
* **desktop:** stabilize runtime qualification prerequisites ([bbb4a91](https://github.com/johnny4young/puntovivo/commit/bbb4a914ea4edb8332648e0b1b9c2a6cc39a937d))
* **e2e:** compose isolated journeys with qualified toolchain ([8033bde](https://github.com/johnny4young/puntovivo/commit/8033bde2b7d249456cc6f871a87dbf729445f31c))
* **e2e:** fail closed on owned-server port collisions ([4b5d2f0](https://github.com/johnny4young/puntovivo/commit/4b5d2f0e8ecfc93db84872a6ce63f357c8ef6849))
* **e2e:** harden empty-installation diagnostics and the heavy lane split ([a55dbfa](https://github.com/johnny4young/puntovivo/commit/a55dbfa11850bba06ece5b603dc7a84278589f9e))
* **e2e:** initialize the suite database outside the Playwright runner ([e7cd235](https://github.com/johnny4young/puntovivo/commit/e7cd2354408542f0b7ea2c0433d1cfa5555fa8ec))
* **e2e:** isolate heavy journeys and sanitize fixture failures ([64d2761](https://github.com/johnny4young/puntovivo/commit/64d27618caa33c38dc305acad2121531a443b147))
* **e2e:** isolate suite-owned runtimes ([ebbe93f](https://github.com/johnny4young/puntovivo/commit/ebbe93f92357fe0d44683dde6c270bdb65333618))
* **e2e:** isolate suite-owned runtimes and fixture environments ([ac0afab](https://github.com/johnny4young/puntovivo/commit/ac0afaba4894f50767cbcb104790ee8caf4ae22b))
* **e2e:** launch desktop package for version metadata ([d34af9b](https://github.com/johnny4young/puntovivo/commit/d34af9b8c8a25b77203d3b4fd1d3c3bb04993c05))
* **e2e:** stabilize locale and tenant calendar journeys ([46df9b5](https://github.com/johnny4young/puntovivo/commit/46df9b5d10c4239680b2a05fb6e7509f49b17fd5))
* **e2e:** validate pharmacy roles across renderer targets ([1ae8ed8](https://github.com/johnny4young/puntovivo/commit/1ae8ed85ab233df3cd5137121960a0142a3e4dec))
* **feedback:** contain toasts on narrow screens ([afb2034](https://github.com/johnny4young/puntovivo/commit/afb20343d75722d8b0130f9c454787e237657211))
* **feedback:** keep toasts right-aligned and click-through ([9b6c1d5](https://github.com/johnny4young/puntovivo/commit/9b6c1d5ea509505bfc559ab6a85612413f0b10ef))
* **inventory:** drop allocations for lots that leave the execute offer ([53111f0](https://github.com/johnny4young/puntovivo/commit/53111f09e6c125a4048d53dbda132307cf06252d))
* **inventory:** refresh expiry state on long-open screens ([a6979f1](https://github.com/johnny4young/puntovivo/commit/a6979f185d0e4bca40db59a1bd3dcc61662aab87))
* **invoice-ocr:** accept sub-cent OCR amounts and reject negative reviewed totals ([422cf9a](https://github.com/johnny4young/puntovivo/commit/422cf9a2915d21bd2d2072f0f259de8c82eff804))
* **invoice-ocr:** require reviewed net costs before confirming purchases ([5465d56](https://github.com/johnny4young/puntovivo/commit/5465d56e7fa89c26c78e619594f951b10ee7b233))
* **invoice-ocr:** use English fallback copy for the totals mismatch warning ([3797900](https://github.com/johnny4young/puntovivo/commit/37979000e7861447dc837fec794910f99c809676))
* **payments:** keep provider news visible behind AI payment proposals ([34a7993](https://github.com/johnny4young/puntovivo/commit/34a7993eae990485ccbe317e24c631793c3080ae))
* **payments:** preserve human review across statement corrections ([7c17069](https://github.com/johnny4young/puntovivo/commit/7c170699844e967c34befcb5112741f2490285ea))
* **perf:** bind Lighthouse CPU diagnostics to the audited frame ([42fa706](https://github.com/johnny4young/puntovivo/commit/42fa7062734b9ac858e8587d402f88bb22a6c017))
* **perf:** only reuse a pnpm npm_execpath for the memory-gate preview ([d9bfa04](https://github.com/johnny4young/puntovivo/commit/d9bfa045dc519ac3f19f79ca56bbcfd691a8c156))
* **purchases:** hash OCR confirmations canonically and match the extraction in SQL ([06de899](https://github.com/johnny4young/puntovivo/commit/06de8992f5b77cb161dd49cc897ec5697b701cad))
* **readiness:** recover unsupported tenant timezones ([a734da0](https://github.com/johnny4young/puntovivo/commit/a734da037b06a686efa5fe6d3c0baa2708b909a7))
* **readiness:** surface the timezone repair code from every date-bound command ([ab05ff8](https://github.com/johnny4young/puntovivo/commit/ab05ff8fcaa39d143535954af16667644b9fa353))
* **sales:** clarify checkout guidance and shortcut markup ([89b5603](https://github.com/johnny4young/puntovivo/commit/89b5603bf904fef68d93e2d28b1a693208ac1e05))
* **sales:** contain mobile cart and checkout ([a83c788](https://github.com/johnny4young/puntovivo/commit/a83c788c0884d5e8e83729a51b9f51f6e528a002))
* **sales:** keep checkout shortcut labels readable ([b524615](https://github.com/johnny4young/puntovivo/commit/b524615ecc9b30107b10bffd49ef35b005985768))
* **sales:** keep large money amounts inside the mobile cart and checkout ([551842c](https://github.com/johnny4young/puntovivo/commit/551842caaa8dee679e02f4de7550246008c4653c))
* **sales:** keep mobile checkout totals fully visible ([8e86d64](https://github.com/johnny4young/puntovivo/commit/8e86d6409c0e2a9ad99f849a9138d8b146716c5f))
* **sales:** label cash suggestions as amounts ([389410a](https://github.com/johnny4young/puntovivo/commit/389410a57e29967a44fce5f2b1f9510ec35d6b31))
* **sales:** order cash shortcuts and tighten exact match ([f4b9483](https://github.com/johnny4young/puntovivo/commit/f4b9483a32292c36c5c0e68a2c57cf907900acf6))
* **sales:** preserve shortcut chip assertions across guidance composition ([d0b7545](https://github.com/johnny4young/puntovivo/commit/d0b7545078a83aeb89c81bec6a581dd1e5f591b8))
* **sales:** qualify honest checkout guidance on current toolchain ([bb8af8d](https://github.com/johnny4young/puntovivo/commit/bb8af8d79019bcda84c3d2ecf0d85f5b28d1b6cf))
* **sales:** read every checkout key hint from the shortcut registry ([99eff5e](https://github.com/johnny4young/puntovivo/commit/99eff5eb1a9e92066a0bc85d91416c09f7f784b1))
* **security:** patch Fastify and preserve cross-platform validation ([9d3e8a0](https://github.com/johnny4young/puntovivo/commit/9d3e8a070d26a5abbbf63442324a627e88068cc4))
* **sequentials:** require a transaction handle for document-number allocation ([c6f4a1a](https://github.com/johnny4young/puntovivo/commit/c6f4a1adbf533efd5829ba31009ce55a729fb225))
* **server:** fail the test type ratchet closed on unbaselineable output ([7eafc75](https://github.com/johnny4young/puntovivo/commit/7eafc7542abb968c219b1ff86141c3ac5a828b23))
* **sites:** interpolate site action labels ([b9980e4](https://github.com/johnny4young/puntovivo/commit/b9980e449c4d70bebf8803bf950af67ec0563a0c))
* **sites:** keep site saves off the readiness refetch path ([0a6679b](https://github.com/johnny4young/puntovivo/commit/0a6679b482718ee5949aabfa5f39a992fa833a02))
* **sites:** name site row actions accessibly ([b7eca09](https://github.com/johnny4young/puntovivo/commit/b7eca0948aec3c37e25af6e4da056fe46aa5c116))
* **sites:** render the inactive location badge with defined warning tokens ([f86fdf3](https://github.com/johnny4young/puntovivo/commit/f86fdf3163d7b57e2be53aae04f462901e88cb3b))
* **sites:** show a tooltip on every site row action ([33195bf](https://github.com/johnny4young/puntovivo/commit/33195bf994744ebfea694d3ca0786030c2664d1c))
* **sync:** fence retries to the observed outbox attempt ([31d1b39](https://github.com/johnny4young/puntovivo/commit/31d1b39cd1c4d590d1b38d38ed71c8a5e4ceaa92))
* **sync:** keep concurrent outbox retries idempotent ([9e18da8](https://github.com/johnny4young/puntovivo/commit/9e18da8c32022e97a56c5ce29590e3399e6bbc39))
* **sync:** process local queue rows atomically ([1f509c0](https://github.com/johnny4young/puntovivo/commit/1f509c0afddac536ca444ff9b48ac9d8ab249d65))
* **toolchain:** preserve cancellation and portable readiness ([e5a227a](https://github.com/johnny4young/puntovivo/commit/e5a227a4b9dd04f8e0bacf62d1d166e03b65de10))
* **toolchain:** remove vulnerable downloader and glob paths ([3691a3f](https://github.com/johnny4young/puntovivo/commit/3691a3f9a209e83860ca8f070f3d544086a20c4a))
* **toolchain:** restore fetch downloader fallback, retries and error release ([658dadc](https://github.com/johnny4young/puntovivo/commit/658dadc1e35bd55cfa6cd7807571036cc585206f))
* **ui:** use adaptive surfaces in assignment and payable dialogs ([eac670a](https://github.com/johnny4young/puntovivo/commit/eac670ab4c1889d7b686a5792cc207ae2708089b))
* **voice:** allow cashiers to check voice availability ([de6a14c](https://github.com/johnny4young/puntovivo/commit/de6a14c1686ec5a0e7f838f6408adf422135e17f))
* **voice:** cancel capture synchronously when the dialog closes or hides ([189dabd](https://github.com/johnny4young/puntovivo/commit/189dabd29b5579090e8d663ec96358d35bb44752))
* **voice:** fence recorder settlement and release cancelled capture ([e2aa5fc](https://github.com/johnny4young/puntovivo/commit/e2aa5fc322bf7f644d3250166b4124e71483fc17))
* **voice:** refresh voice availability after AI settings saves ([f029ac1](https://github.com/johnny4young/puntovivo/commit/f029ac150725eb0ac6bfca1fd006998ba932efc7))
* **voice:** restore dialog focus and cancel stale recording work ([5fccf8b](https://github.com/johnny4young/puntovivo/commit/5fccf8b1fb4f50251f15a5b1fe43fcc469cef61f))
* **web:** clear route fallbacks on navigation and announce them ([1f52d3f](https://github.com/johnny4young/puntovivo/commit/1f52d3f1929c7c2e1b4a0e5fab57d1abf5abf3fe))
* **web:** keep render failures private and recoverable ([3f1dbc3](https://github.com/johnny4young/puntovivo/commit/3f1dbc39ea61bfd50040096bda35e26dba670dae))
* **web:** preload boot display faces to remove login font-swap shift ([e3b95d1](https://github.com/johnny4young/puntovivo/commit/e3b95d1b1bc67318ca3e3e12e1d78eaf1ea8d316))
* **web:** safe render fallbacks and recoverable route boundaries ([354fc15](https://github.com/johnny4young/puntovivo/commit/354fc153b12f827d2840a2e6ed0ee838869a5f46))


### Performance

* **dashboard:** reuse tenant clock and zone formatters for business days ([017170f](https://github.com/johnny4young/puntovivo/commit/017170ff1eecef14cab55e80ae08633103855963))
* **web:** collect shared startup modules into one app-shell chunk ([39e2c7e](https://github.com/johnny4young/puntovivo/commit/39e2c7e096f563b47667c0740072ae44e6598f09))
* **web:** re-baseline the auditLogs namespace for the AI budget audit actions ([f3fb1fd](https://github.com/johnny4young/puntovivo/commit/f3fb1fd383b0780be92fff3236073b309674bf57))


### Refactors

* **ai:** share the budget month window with Copilot quota admission ([59f61ee](https://github.com/johnny4young/puntovivo/commit/59f61ee775708f3f8255efd80f7d18eb7fd740da))
* **auth:** mint session CSRF companions once per request path ([2d2fe1b](https://github.com/johnny4young/puntovivo/commit/2d2fe1bd0c77a13d23e02b8de0808aadb85e71ed))
* **perf:** hoist Lighthouse build-script constants and defaults ([a2daa11](https://github.com/johnny4young/puntovivo/commit/a2daa11ce4041e2cae1882d2792b6b394d6eb597))
* **sales:** remove unused cashier pace preference store ([d528e13](https://github.com/johnny4young/puntovivo/commit/d528e13451d4c848bb640f2d500a3098a807bdbd))
* **sequentials:** drop remaining allocator transaction casts ([11342e0](https://github.com/johnny4young/puntovivo/commit/11342e0c9716347da6aebf41367bffdf6cdcd4e2))
* **sequentials:** narrow transaction executor capabilities ([26effd8](https://github.com/johnny4young/puntovivo/commit/26effd807ecbb8fcc2ff29596d41b43ede23e8ad))
* **sequentials:** narrow transaction executor capabilities ([1a4bd19](https://github.com/johnny4young/puntovivo/commit/1a4bd19cfd8de5ec642444ab5389c52aefc77d31))
* **server:** type sequential allocation by required executor methods ([d9c11e3](https://github.com/johnny4young/puntovivo/commit/d9c11e3305f402d7a08db58f7da1948446718969))
* **surfaces:** drop orphaned placeholder copy and stale surface docs ([c80c0f1](https://github.com/johnny4young/puntovivo/commit/c80c0f1ee12275fb778f1437cb8b1b263d618eb9))
* **surfaces:** remove unreachable renderer placeholders ([c6c5a24](https://github.com/johnny4young/puntovivo/commit/c6c5a242f872a93ab9a1a74af45330d9d169a138))
* **sync:** stamp outbox failures with the push transaction clock ([1162540](https://github.com/johnny4young/puntovivo/commit/1162540a54484c60ae953df5d210b5889da8589d))
* **web:** remove unused Electron facade ([61d789d](https://github.com/johnny4young/puntovivo/commit/61d789d9f3f346d55888fe0ee105c62c5ac43a6e))
* **web:** remove unused helper exports ([6bb550d](https://github.com/johnny4young/puntovivo/commit/6bb550ddce0ef64f2ecb92870832eee6ee6c1dab))

## [1.14.4](https://github.com/johnny4young/puntovivo/compare/v1.14.3...v1.14.4) (2026-09-16)


### Bug Fixes

* **release:** block the macOS spell server lines again ([fcc6daf](https://github.com/johnny4young/puntovivo/commit/fcc6dafcb4aa1c497ee6a815c7b6fbe8f606c7ce))

## [1.14.3](https://github.com/johnny4young/puntovivo/compare/v1.14.2...v1.14.3) (2026-09-15)


### Bug Fixes

* **desktop:** turn off the builtin spellchecker ([7ac7cae](https://github.com/johnny4young/puntovivo/commit/7ac7cae65bd9af79b2cb60ab6741e2df2eb2b760))

## [1.14.2](https://github.com/johnny4young/puntovivo/compare/v1.14.1...v1.14.2) (2026-09-12)


### Bug Fixes

* **release:** unblock the signed macOS desktop build ([818d049](https://github.com/johnny4young/puntovivo/commit/818d049cca5919ba39c062c47da03d329a544b9d))

## [1.14.1](https://github.com/johnny4young/puntovivo/compare/v1.14.0...v1.14.1) (2026-09-11)


### Bug Fixes

* **desktop:** sync durable writes through writable handles on Windows ([3c044eb](https://github.com/johnny4young/puntovivo/commit/3c044ebdecb47390a159d61fbf89aee24fb36e82))
* **release:** drive the first-use claim in the packaged desktop smoke ([8733e36](https://github.com/johnny4young/puntovivo/commit/8733e368702c9a4d2bd2163915f5c8d99c38302f))
* **release:** require the backup manifest schema the desktop writes ([3352a91](https://github.com/johnny4young/puntovivo/commit/3352a91a4bfbe174845fe6fddbe0f3cafef33edf))
* **release:** settle the packaged renderer before smoke shutdown ([fe9ab85](https://github.com/johnny4young/puntovivo/commit/fe9ab8544b2ca1ba08ac116d35259af4b9e614dd))
* **release:** unblock the packaged desktop smoke after first-use ownership ([e07c371](https://github.com/johnny4young/puntovivo/commit/e07c371c816645e87ecae841da446e212deab3a9))
* **release:** wait for in-flight renderer requests before smoke shutdown ([3a9c3b3](https://github.com/johnny4young/puntovivo/commit/3a9c3b3c097b53db06c4a15126ceebfbbcf1a03b))
* **sequentials:** reject a site filter owned by another tenant ([258249a](https://github.com/johnny4young/puntovivo/commit/258249ae8a723ab1fb0518c912068ac1a998b10b))
* **tenant:** keep each tab's requests on the site it shows ([154bda7](https://github.com/johnny4young/puntovivo/commit/154bda72cd4c08732a258e51191acace1ad37471))
* **tenant:** keep the active site owned by its tenant and tab ([a5cea5f](https://github.com/johnny4young/puntovivo/commit/a5cea5f5dd21cdf6b7235aae6a676d28b3ea3951))
* **trpc:** leave a request without a site when its site header is invalid ([76982b4](https://github.com/johnny4young/puntovivo/commit/76982b45ef8e7e1ef3a2bfb10ea5560ddbd846f6))


### Performance

* **products:** scope pharmacy search to owning tenants and gate search per tenant shape ([5e3a894](https://github.com/johnny4young/puntovivo/commit/5e3a8946534282c06c95a4f1a74121d891e495c0))
* **products:** skip pharmacy metadata scans for tenants without profiles ([8275c51](https://github.com/johnny4young/puntovivo/commit/8275c51d5a24561e497c19f52d729895a84801f2))

## [1.14.0](https://github.com/johnny4young/puntovivo/compare/v1.13.0...v1.14.0) (2026-09-10)


### Features

* **auth:** create secure first-use business ownership ([a61c24d](https://github.com/johnny4young/puntovivo/commit/a61c24d0c5a0b7f8ac4cf42a9ce35f83770b82ea))
* **finance:** link quotations and supplier payables ([63083a8](https://github.com/johnny4young/puntovivo/commit/63083a814f6227806edd73d11dddb106700ac938))
* **fulfillment:** harden reservations delivery and signed order intake ([ae0bf35](https://github.com/johnny4young/puntovivo/commit/ae0bf35719f4597ba57ce96027dd8e6fd1c5f248))
* **inventory:** reconcile exact lot and serial counts ([62dda90](https://github.com/johnny4young/puntovivo/commit/62dda90460d17fff11bde10adb0b206a7a01cc16))
* **inventory:** reconcile retail counts and replenishment ([5061246](https://github.com/johnny4young/puntovivo/commit/5061246fd1d24024a505c430f832c84841319530))
* **inventory:** trace lot procurement and transformations ([10aa820](https://github.com/johnny4young/puntovivo/commit/10aa82024704333f00d01ce0dfebc9b0f545889a))
* **kds:** persist versioned kitchen preparation and routing ([0915a01](https://github.com/johnny4young/puntovivo/commit/0915a01034ed3b566bfa497084773c17270a9ddd))
* **payroll:** add reviewed Colombia pre-payroll evidence ([3e543a9](https://github.com/johnny4young/puntovivo/commit/3e543a9f7d1883e74283e7658ffae5cb3632114a))
* **pharmacy:** enforce policy and lot custody ([5cf1768](https://github.com/johnny4young/puntovivo/commit/5cf1768d0cb3cd585bd11205d5742d33a2d5d736))
* **promotions:** redeem customer value at checkout ([cd7c7ab](https://github.com/johnny4young/puntovivo/commit/cd7c7ab512d9d2162613b955d2bfd71094896961))
* **restaurants:** edit multiple modifiers per order line ([fefd218](https://github.com/johnny4young/puntovivo/commit/fefd218ac06026458931fde25475fd83a477c107))
* **restaurants:** make table service and recovery transactional ([40e5fa9](https://github.com/johnny4young/puntovivo/commit/40e5fa9fdfee9f10b451a8baccfd48770fc835ee))
* **restaurants:** manage approved site add-on catalogs ([3cf2926](https://github.com/johnny4young/puntovivo/commit/3cf2926c31f681acb0d6adc69305ff5c6910cc30))
* **sales:** normalize returns and store credit ([12e7b4c](https://github.com/johnny4young/puntovivo/commit/12e7b4c1f82cb34bef017f8078fb3c1b4920a935))
* **stack:** integrate the reviewed business-readiness layers ([7958c2a](https://github.com/johnny4young/puntovivo/commit/7958c2aaeca877cda69dca7986a3f2a52fccfc7c))
* **surfaces:** add private customer display and vertical readiness ([35a83c7](https://github.com/johnny4young/puntovivo/commit/35a83c7cc531468521ce3aa094573deb7064f0d2))
* **verticals:** support hardware and butchery operations ([12c32bd](https://github.com/johnny4young/puntovivo/commit/12c32bd0bf0d23e620e376a014b16c8040aa9591))
* **workforce:** complete effective employment and shift management ([11c3014](https://github.com/johnny4young/puntovivo/commit/11c301417d4d9d3b773d2d0768e82b2a29dd8abc))


### Bug Fixes

* **a11y:** respect reduced motion while checkout loads ([be6b08d](https://github.com/johnny4young/puntovivo/commit/be6b08d449426f38d60f2bc48672826c05e9c798))
* **approvals:** serialize fresh PIN decisions ([8c817ec](https://github.com/johnny4young/puntovivo/commit/8c817ecc4f3cfd967a1c273a1fe1083809496cbd))
* **audit:** bound SQLite working set during chain verification ([796ab66](https://github.com/johnny4young/puntovivo/commit/796ab660da1eb1d3d5b6b0f1094f74a2ecc06186))
* **auth:** fence recovery and session handoffs ([57acea0](https://github.com/johnny4young/puntovivo/commit/57acea0cf7d59c510774ec5cc7399f19474474ea))
* **auth:** initialize CSRF before first-paint telemetry ([d31fd20](https://github.com/johnny4young/puntovivo/commit/d31fd207953c299f96dbe5339cd6e0f126b7ae2e))
* **auth:** match the tenant settings projection to the client contract exactly ([12243a8](https://github.com/johnny4young/puntovivo/commit/12243a8a6924f53bd12fb64c338f2e3348bdc533))
* **auth:** stop publishing the tenant settings blob to every authenticated user ([3fce926](https://github.com/johnny4young/puntovivo/commit/3fce92638fbc629abdba24363d4d77050ff9ad01))
* **cash-sessions:** require a role on the drawer writes, not just an envelope ([185d51d](https://github.com/johnny4young/puntovivo/commit/185d51de6b3dc5687b1784a6c51cc480274b850f))
* **ci:** decide the audit-chain RSS gate on a median, not one sample ([c6ba065](https://github.com/johnny4young/puntovivo/commit/c6ba06500af9018e398fb91a3af2826d55ac947a))
* **ci:** judge the Lighthouse score against the real shared-runner spread ([c09814c](https://github.com/johnny4young/puntovivo/commit/c09814c0d90b18f19ffbb9e1bbdce982c3326c65))
* **ci:** run the workspace gates on stacked pull requests ([54ba518](https://github.com/johnny4young/puntovivo/commit/54ba518faec61d68ff3018490166447f4e759a89))
* **ci:** survive a transient advisory-registry outage instead of misreporting it ([b6c4f81](https://github.com/johnny4young/puntovivo/commit/b6c4f81bdfd489531afe3c7300c6f9d1e0c5bd5a))
* **commands:** bind BOTH the site and the actor into command identity ([2517a85](https://github.com/johnny4young/puntovivo/commit/2517a856fbb2f61391b7f0b906b5836d700d8cfe))
* **commands:** close the replay holes in the critical-command envelope ([caa1109](https://github.com/johnny4young/puntovivo/commit/caa1109de7e4ab46c8dc133e62ad95a55ddf550d))
* **commands:** expire a retained envelope before the retry can find it ([2609df7](https://github.com/johnny4young/puntovivo/commit/2609df7ded966cd29332b6aba7736fa0a2423ad0))
* **commands:** translate lock contention on the compatibility completion ([91cbea2](https://github.com/johnny4young/puntovivo/commit/91cbea290961bfa035fe60b13724368bbae2fc03))
* **core:** harden business transaction invariants ([2d949f3](https://github.com/johnny4young/puntovivo/commit/2d949f359baa0f1ac04d1d49d677833708aa26e5))
* **core:** reject impossible expiry dates and close the review gaps ([4378386](https://github.com/johnny4young/puntovivo/commit/4378386a6de4a00d0eb1bb06dad386971e281f3f))
* **customers:** put the ledger writes on the critical-command path ([db0f4ba](https://github.com/johnny4young/puntovivo/commit/db0f4ba7e90cd8985027ba23982698f60854b56a))
* **customers:** reject rounded-zero ledger entries and contain UI errors ([b9655c2](https://github.com/johnny4young/puntovivo/commit/b9655c298a5549f234d57274fe93a464c57cb75f))
* **customers:** round ledger amounts before they reach the balance ([9062726](https://github.com/johnny4young/puntovivo/commit/9062726c1606144c4fe3491ef289d1cf99b657dc))
* **dashboard:** book top products as dated events like every other period ([7cab0cd](https://github.com/johnny4young/puntovivo/commit/7cab0cd1aec4db0db7075c619eb2180fdc319d80))
* **db:** bound read mapping below the write cache ([02c73c7](https://github.com/johnny4young/puntovivo/commit/02c73c7a7f27ca62b3e1ec23dff88c07f8c0574a))
* **db:** carry return_state through the sales table rebuild ([46d3c48](https://github.com/johnny4young/puntovivo/commit/46d3c483a64ae52fb46191f1ad49f1462bc56e9b))
* **db:** file the counts snapshot against its own migration ([939cd90](https://github.com/johnny4young/puntovivo/commit/939cd9057160ea0d5ca57a03f634fb2e7071ce67))
* **db:** file the promotions snapshot against its own migration ([3f28e0d](https://github.com/johnny4young/puntovivo/commit/3f28e0d490ac00c17edf7db4e3177394993567c1))
* **db:** keep the return line snapshots nullable, as 0052 writes them ([1942d4e](https://github.com/johnny4young/puntovivo/commit/1942d4e3688303ebe928d5efcf7fe879c296f151))
* **db:** keep the sale return item snapshots not null in the schema ([2b2354a](https://github.com/johnny4young/puntovivo/commit/2b2354a79d0a86ab77c810ea5ab2e5b020b762f0))
* **db:** make the newest snapshot agree with the SQL about sales.return_state ([08fa497](https://github.com/johnny4young/puntovivo/commit/08fa49792e4792f0178901e50f8d26ba6764214f))
* **db:** number the kitchen migrations off the real stacked base ([869815b](https://github.com/johnny4young/puntovivo/commit/869815b1cd5dfc1635c814d5ede0cbb5e8ffeff5))
* **db:** point the adoption tests at the restacked migration numbers ([97f26a1](https://github.com/johnny4young/puntovivo/commit/97f26a13727c45c2fd51f8552c935d2c87791cf7))
* **deps:** advance the fast-uri and xmldom security floors ([b178994](https://github.com/johnny4young/puntovivo/commit/b1789948fcee37dfda325631bec70ff3c9d5d0a2))
* **deps:** raise the js-yaml floor onto the patched release ([14835f1](https://github.com/johnny4young/puntovivo/commit/14835f1c8795192f6ef61625897770143568872b))
* **desktop:** authorize the data bridge on role, not identity alone ([05d8c65](https://github.com/johnny4young/puntovivo/commit/05d8c6550fc969f166586cd2e40199f9cdec6ce5))
* **desktop:** protect raw outbox access and align bridge contracts ([e72f5cf](https://github.com/johnny4young/puntovivo/commit/e72f5cf70c6e806bcacbe9e53a535be927459b0f))
* **desktop:** ship a curated menu so a packaged build has no developer console ([5285d83](https://github.com/johnny4young/puntovivo/commit/5285d83871f524c95d88c78de7acc16b6a5735ec))
* **external-orders:** pass opaque connector IDs unambiguously ([1e0e248](https://github.com/johnny4young/puntovivo/commit/1e0e2488a2d80703c6c9d274844868cc7dc2fb71))
* **finance:** close the payable and quotation review gaps ([855d323](https://github.com/johnny4young/puntovivo/commit/855d3234f78ccdc1ecd5d9cec43c633b1ea9ee9a))
* **fiscal:** freeze one checkout identity for receipts and fiscal intents ([1e49f6c](https://github.com/johnny4young/puntovivo/commit/1e49f6c028ad807d2979c72648a2e5de7396adb0))
* **fiscal:** make the numbering guards real on every path that advances ([591f9ed](https://github.com/johnny4young/puntovivo/commit/591f9ed45df2be0da640905f62f674f647e08aa0))
* **fiscal:** never put a name on a document the sale did not record ([c6da2af](https://github.com/johnny4young/puntovivo/commit/c6da2af40820fdefe3937943d12cc95e16dbf71f))
* **fulfillment:** read the return axis from return_state, not payment_status ([c63086a](https://github.com/johnny4young/puntovivo/commit/c63086a874e15c864f79e6432765ba1a447af9b3))
* **inventory:** canonicalise sub-epsilon residue at the balance mutation seam ([b652f51](https://github.com/johnny4young/puntovivo/commit/b652f51cb6457397e28a9c84a4e1d3c334864c3e))
* **inventory:** decide tab visibility with one rule, not stacked filters ([49abbbf](https://github.com/johnny4young/puntovivo/commit/49abbbfe710c1bf1ecd95a50522b204aabdf20af))
* **inventory:** finish createMovement inside its own write transaction ([74db50f](https://github.com/johnny4young/puntovivo/commit/74db50fb547d91b55c7d90e409e536793e5a66b0))
* **inventory:** hide the manager-only controls tab from a cashier ([e11afb7](https://github.com/johnny4young/puntovivo/commit/e11afb72d9038bd9e76501134c1dbc948c2e173b))
* **inventory:** keep the strict expiry parser through the module move ([729aac1](https://github.com/johnny4young/puntovivo/commit/729aac142db65b66393021e798aad17d96d6e795))
* **inventory:** open the primary site balance at zero, not the tenant total ([7c9ba89](https://github.com/johnny4young/puntovivo/commit/7c9ba892cfff40b60b2c33fe8790fbc3457ba701))
* **inventory:** preserve exact carrying values across operational workflows ([d8fa75e](https://github.com/johnny4young/puntovivo/commit/d8fa75ea9b79f2e1dadfbefb564a78d836acc952))
* **inventory:** price a replenishment draft from the current cost ([19552df](https://github.com/johnny4young/puntovivo/commit/19552df1e6cb954e084be5da4a6c2f50bf794a6b))
* **inventory:** settle a within-tolerance void debit to zero ([7d9ff82](https://github.com/johnny4young/puntovivo/commit/7d9ff82669045ae7b1286b1d48739150282a6767))
* **inventory:** stop epsilon-tolerated debits persisting negative balances ([c510bb6](https://github.com/johnny4young/puntovivo/commit/c510bb6dc00dfbeb2fb497ab02eb0c72aedc63fb))
* **inventory:** stop leaking the expected quantity of a blind count ([62e7263](https://github.com/johnny4young/puntovivo/commit/62e72631ee72f9e6cfbf59d7a0304598c4ae5cbb))
* **inventory:** validate lot dates with one strict parser on both sides ([7dc2246](https://github.com/johnny4young/puntovivo/commit/7dc2246f122ab8fcf652266866429abd5daba0be))
* **kds:** key the default station on its code and keep tableless labels ([67f0c76](https://github.com/johnny4young/puntovivo/commit/67f0c76c98853b9b9bc64743d78356e64d022b5e))
* **kds:** never label a column with one ticket's frozen station name ([2cfb7cd](https://github.com/johnny4young/puntovivo/commit/2cfb7cded960a6c1d275cdad6817b555936eaa3c))
* **loyalty:** give the form and the API one set of redemption bounds ([84ea6fd](https://github.com/johnny4young/puntovivo/commit/84ea6fd17836f2fc35dd82aa54bf09dafe3009bf))
* **money:** conserve partial refunds and dated margin snapshots ([39038cd](https://github.com/johnny4young/puntovivo/commit/39038cdb12f61234a166f5501322b9f5576b49f8))
* **money:** round money sums inside SQL, where roundMoney cannot reach ([54da0dd](https://github.com/johnny4young/puntovivo/commit/54da0ddf86fe99903b7bd46bf46934dce00ebdce))
* **money:** round the credit projection and the counted drawer ([2e776d5](https://github.com/johnny4young/puntovivo/commit/2e776d586fc61315060ec200227ef797bde8a7ad))
* **payables:** report the real uninvoiced count, not the picker length ([311616a](https://github.com/johnny4young/puntovivo/commit/311616ad919043228692e795e418dff2b10dd9b2))
* **perf:** reduce desktop startup and FTS lookup overhead ([de5f582](https://github.com/johnny4young/puntovivo/commit/de5f5826f7296d7f5a61a79e783324ac54312019))
* **procurement:** make commands atomic by site ([19b0089](https://github.com/johnny4young/puntovivo/commit/19b0089525284d31c9bd3315f075359a04990b80))
* **products:** freeze tracking identity while a transformation can be voided ([6faad19](https://github.com/johnny4young/puntovivo/commit/6faad19a149d413a36b4e2aeb06167cc1d1122f9))
* **products:** require an explicit base unit before converting a scale payload ([4f96adf](https://github.com/johnny4young/puntovivo/commit/4f96adf882cd7fc2a601f37a60305585bb611f4e))
* **products:** resolve the category FK against the caller tenant ([30c74c6](https://github.com/johnny4young/puntovivo/commit/30c74c645a66931d5fbb2cc4299e2cb1cb98d486))
* **promotions:** judge eligibility at writer time and close the targeting gaps ([302e69e](https://github.com/johnny4young/puntovivo/commit/302e69e3a4309fa568972033cdaad9df5878d172))
* **promotions:** stop the FEFO expiry test rotting against the calendar ([92dea86](https://github.com/johnny4young/puntovivo/commit/92dea86f1cd7442f520308842bc3fb31c44f57c6))
* **providers:** decide and delete a provider in one write transaction ([76f5a3d](https://github.com/johnny4young/puntovivo/commit/76f5a3d00925af44789235f03fc16ca056861773))
* **providers:** paginate all invoiceable purchases with retained selection ([306017a](https://github.com/johnny4young/puntovivo/commit/306017a07baa4b0cce6893aa8d1acacb648749dd))
* **purchases:** settle a within-tolerance reversal debit instead of going negative ([8a92cbc](https://github.com/johnny4young/puntovivo/commit/8a92cbc8704fc6821258b8f51db00ca7d25d35e5))
* **quotations:** re-ask the server whether a quotation is still convertible ([e0bf071](https://github.com/johnny4young/puntovivo/commit/e0bf07135795a17b42e90832e8b76e24daefc6ba))
* **quotations:** refuse to snapshot a deactivated base unit ([568baf6](https://github.com/johnny4young/puntovivo/commit/568baf6c273ee244de7634e973bb628fe0399553))
* **receipts:** carry the frozen promotion and point evidence onto the receipt ([c4ef096](https://github.com/johnny4young/puntovivo/commit/c4ef09693efa586085bd650f1a61a75536128a56))
* **receipts:** preserve legacy custom tender labels ([af5946b](https://github.com/johnny4young/puntovivo/commit/af5946bda7e1af4f5e67ac6d41bb73184cf337a6))
* **reports:** book returns as dated events instead of restating closed periods ([f9c8b57](https://github.com/johnny4young/puntovivo/commit/f9c8b57200aa61ddc7b86a6c67611a0c43218c7d))
* **reports:** pass the refund windows their exclusive upper bound ([05c750b](https://github.com/johnny4young/puntovivo/commit/05c750b9dd9d9cfb893492d5840752457a4682c0))
* **reports:** reconcile tax-exclusive profit and ticket discounts ([e898c0d](https://github.com/johnny4young/puntovivo/commit/e898c0d73542606db48bbf969883d0a84a1848a8))
* **repo:** stop the generated changelog from failing the hygiene gate ([accddd0](https://github.com/johnny4young/puntovivo/commit/accddd017dd360e463e465b3c674f401e822891a))
* **restaurants:** check the dine-in entitlement before the command envelope ([7f021c8](https://github.com/johnny4young/puntovivo/commit/7f021c8c164cb4cfd2c6109f9e0d0658ba4c39f1))
* **returns:** correct replication, locale races and return provenance ([c4ade18](https://github.com/johnny4young/puntovivo/commit/c4ade18d1f5fecf94def46648d2cc09ce19e1c37))
* **runtime:** fence outbox settlement and harden responsive shell ([6402ed4](https://github.com/johnny4young/puntovivo/commit/6402ed4f2b2d3be8b6b318423dba5abb8582c6c1))
* **sales:** bound startup work and preserve display identity ([08e9c1f](https://github.com/johnny4young/puntovivo/commit/08e9c1f4aab5d67fd98cf8187ed1f44e166d4bef))
* **sales:** bump the persisted cart version for the return-origin fields ([1226fdf](https://github.com/johnny4young/puntovivo/commit/1226fdf9d0bdf9abfa439e37a3e7aa81f60d3316))
* **sales:** bump the persisted cart version so the new fields backfill ([4aa2b94](https://github.com/johnny4young/puntovivo/commit/4aa2b943d9063ad6c78cbce4732ea8686d7e9a14))
* **sales:** decide the price-override boundary the same way at every price ([a521ebd](https://github.com/johnny4young/puntovivo/commit/a521ebd3c30371acf3c703dd9bb42461618efa25))
* **sales:** split return state off the payment status column ([3fdda80](https://github.com/johnny4young/puntovivo/commit/3fdda808586e6c77567708aee922076f2a7106f5))
* **sales:** stop the return-state migration inventing collection state ([e01486a](https://github.com/johnny4young/puntovivo/commit/e01486a4fd64223004d1c0f4fec4c1b4e1dbeb73))
* **scanner:** refuse a weight label whose mass base unit was deactivated ([752c19e](https://github.com/johnny4young/puntovivo/commit/752c19e5806ceebb159b5230313a0fb3df3804bd))
* **search:** bound FTS content reads without losing matches ([a5c027d](https://github.com/johnny4young/puntovivo/commit/a5c027d895a0f3fb603761e978d7f7739866e57f))
* **server:** trust one proxy hop in site_hub, not every proxy in the chain ([fce2d92](https://github.com/johnny4young/puntovivo/commit/fce2d921b82528ccdc1274af2f30d31b24f5675c))
* **staff:** cancel time-clock reads on menu teardown ([3a49dda](https://github.com/johnny4young/puntovivo/commit/3a49dda6785aab6cd31409ee19977946656ef1bf))
* **sync:** hold a regulated product's lots local, not just its base row ([80b9e62](https://github.com/johnny4young/puntovivo/commit/80b9e62ff6548614eeda7ef33dd79f97a726700e))
* **sync:** hold regulated aggregates local at every outbox writer ([8a10374](https://github.com/johnny4young/puntovivo/commit/8a1037405ef6ef2e46ca4b055ce7a680060d43e5))
* **ui:** cancel operator alert reads on unmount ([263cd28](https://github.com/johnny4young/puntovivo/commit/263cd28433dd5e769cddd1e00b3fd82489fd9f74))
* **web:** prevent shell and POS translation waterfalls ([1a4f535](https://github.com/johnny4young/puntovivo/commit/1a4f53501e9afa41ad8b90a06f7b8cbaa16e9d28))
* **web:** refuse a repeated confirm on every money modal ([c6acb61](https://github.com/johnny4young/puntovivo/commit/c6acb61f69fe4662c6f783b5bf36fe50e7c9d8ff))
* **whats-new:** scope announcements to the publishing tenant ([70cf3ec](https://github.com/johnny4young/puntovivo/commit/70cf3ec4d38dd999bce45f73d6277cdf77173a93))


### Performance

* **import:** avoid discarded product detail hydration ([12e81cb](https://github.com/johnny4young/puntovivo/commit/12e81cbc94a92a3f83ff03d09dc0e5ebf2661689))
* **search:** bound ranking and reuse indexed hydration ([e2d19ef](https://github.com/johnny4young/puntovivo/commit/e2d19ef280424ecdde3bdfdea7c62d1fa1ac6b90))
* **search:** reuse bounded FTS statements ([7ae2166](https://github.com/johnny4young/puntovivo/commit/7ae216663b27f8f08dd2df4791f2dd0b6e2dc887))
* **search:** reuse tenant-safe exact-code statements ([844a64d](https://github.com/johnny4young/puntovivo/commit/844a64dd2fa62967d019869b5f73b3d568477f60))
* **web:** keep lazy vendors out of POS startup ([abc1ddc](https://github.com/johnny4young/puntovivo/commit/abc1ddcf88f19b8659d84ad26dbc37ceede2f8db))


### Refactors

* **inventory:** read the movement stock total back from the rollup ([c9d68bf](https://github.com/johnny4young/puntovivo/commit/c9d68bf35817aec246cf033a9871028ce2799a44))
* **reports:** drop the day-close filter product-revenue now owns ([e275330](https://github.com/johnny4young/puntovivo/commit/e275330d2134fe4d1867566bb4da6aff6c6e69b7))

## [1.13.0](https://github.com/johnny4young/puntovivo/compare/v1.12.0...v1.13.0) (2026-09-04)


### Features

* **approvals:** approve checkout inline ([d0c92bb](https://github.com/johnny4young/puntovivo/commit/d0c92bba8556b9463f615a593cf92c334bfdc0b2))
* **auth:** renew Store Hub sessions ([e258912](https://github.com/johnny4young/puntovivo/commit/e2589126945bcb28a7515042410ad876d054bdc2))
* **categories:** simplify category creation ([14283e4](https://github.com/johnny4young/puntovivo/commit/14283e4cd8d87d5245c72393f89e44529ca1ebb5))
* **company:** add guided business setup ([498ddde](https://github.com/johnny4young/puntovivo/commit/498ddde0f9452063b79b97e702338549aaa49fbe))
* complete post-212 autonomous hardening ([#213](https://github.com/johnny4young/puntovivo/issues/213)) ([df8cb69](https://github.com/johnny4young/puntovivo/commit/df8cb6906acf2c0dcad648a8826e804aeddcc3c3))
* **customer-catalogs:** simplify fiscal setup ([af07d63](https://github.com/johnny4young/puntovivo/commit/af07d636f069983d24e51ebcd0428a7d0e5e8145))
* **customers:** simplify customer creation ([583e159](https://github.com/johnny4young/puntovivo/commit/583e15988ae3873a0a582a3b80023b5b65b9de77))
* deliver the validated operations and recovery wave ([#181](https://github.com/johnny4young/puntovivo/issues/181)) ([b6430f1](https://github.com/johnny4young/puntovivo/commit/b6430f11542802fa90f52a20d115fc771c0bc5cd))
* **design-system:** add task-oriented primitives ([d2ca234](https://github.com/johnny4young/puntovivo/commit/d2ca234c9f697fcb66cd5e4f5656bb05751aca93))
* **design-system:** complete task-oriented surfaces ([cab23e5](https://github.com/johnny4young/puntovivo/commit/cab23e51c7646d6384fca1640e19a6f668fb505b))
* **desktop:** auto-update via electron-updater instead of update-electron-app ([61c9474](https://github.com/johnny4young/puntovivo/commit/61c9474c60aa4a4916ee25a088796b5a7c6100db))
* **desktop:** evaluate Electron 43 runtime on the 43.4.1 line ([#208](https://github.com/johnny4young/puntovivo/issues/208)) ([56f40f7](https://github.com/johnny4young/puntovivo/commit/56f40f7301b80e33044c94f3ae718fcb756cf7d1))
* **fonts:** self-host font families, drop the font CDN, realign types node ([#201](https://github.com/johnny4young/puntovivo/issues/201)) ([7a72fdd](https://github.com/johnny4young/puntovivo/commit/7a72fdd68841b95b427559529c55cc65c8d102f0))
* **geography:** guide location setup ([e348862](https://github.com/johnny4young/puntovivo/commit/e348862495ca41aa549ed064aae9e17e349fa36e))
* **inventory:** actionable expiry radar — audited discount suggestions + POS badge (ENG-199) ([#140](https://github.com/johnny4young/puntovivo/issues/140)) ([a564fdd](https://github.com/johnny4young/puntovivo/commit/a564fddded2f0fe878b83c3b6e4732bf54517bb4))
* **inventory:** audit stock transfers ([c92bed7](https://github.com/johnny4young/puntovivo/commit/c92bed73132f094d2cd769571d10980b0b700b74))
* **inventory:** units/lots/FEFO + margin/COGS reporting core + deep-review hardening & auth rotation ([#132](https://github.com/johnny4young/puntovivo/issues/132)) ([583c9a4](https://github.com/johnny4young/puntovivo/commit/583c9a48e687012a3852a31da36b0afbb10e7c39))
* iteration-2 quick wins — lot sync fix, checkout sounds, live cash semaphore, margin traffic light, property tests (ENG-192..196) ([#134](https://github.com/johnny4young/puntovivo/issues/134)) ([09c020f](https://github.com/johnny4young/puntovivo/commit/09c020fdb03f3b8177263c6b1b6b456e90e2e769))
* **locations:** simplify location creation ([39dea1b](https://github.com/johnny4young/puntovivo/commit/39dea1b9c7c1d6be5e0d6c04f561b68e7e5e9245))
* **loyalty:** admin program card, customer ledger panel, and draft-completion customer attach ([#152](https://github.com/johnny4young/puntovivo/issues/152)) ([1aeecee](https://github.com/johnny4young/puntovivo/commit/1aeecee76a8d6180ebbbabe9e2a95ee2182297bd))
* **navigation:** add task-first experience layer ([0434274](https://github.com/johnny4young/puntovivo/commit/0434274fff947c74e1b69811f0bcb7bb5ce3a6e5))
* **navigation:** simplify advanced tools ([6155304](https://github.com/johnny4young/puntovivo/commit/61553049d34c9dc69ba4a34e12158f63952bc914))
* NIT verification digit, vertical presets, schema-downgrade guard, and website SEO/lead capture ([#157](https://github.com/johnny4young/puntovivo/issues/157)) ([af2dedc](https://github.com/johnny4young/puntovivo/commit/af2dedc6d017c0fd3afbffe9792e849b5bee7d23))
* **observability:** add privacy-safe task measurement ([af49675](https://github.com/johnny4young/puntovivo/commit/af496750e99f6ae549c5ec31168d61fc14b82462))
* **observability:** measure real payment recovery ([fc88826](https://github.com/johnny4young/puntovivo/commit/fc888268e086582adfdbc905b2e63c51d3e4f169))
* **operations:** add emergency recovery playbooks ([9b3beff](https://github.com/johnny4young/puntovivo/commit/9b3beff42a660618e34fec079b38192cb23331a6))
* **operations:** establish recovery ownership ([78f2f3f](https://github.com/johnny4young/puntovivo/commit/78f2f3f9ceb06180f8f3b78c908242bd8fa0f4fc))
* **operations:** focus recovery handoffs ([75467b8](https://github.com/johnny4young/puntovivo/commit/75467b8d7a9d4c940072fcb2bac0103435bee5d6))
* **operations:** simplify recovery guidance ([f2c2bbd](https://github.com/johnny4young/puntovivo/commit/f2c2bbd674d19daa989888ed932f99ca26447afc))
* **products:** add progressive quick creation ([98fa1b8](https://github.com/johnny4young/puntovivo/commit/98fa1b800bada7b481a854adde7d951fcab112a9))
* **providers:** simplify provider creation ([6051f8a](https://github.com/johnny4young/puntovivo/commit/6051f8aa81d1e5e7f097255faacca6404a6a3bcd))
* **purchases:** audit inventory receipts ([5b58a22](https://github.com/johnny4young/puntovivo/commit/5b58a22bdba21a6fac8cd3b6354b692661b4f5c5))
* **realtime:** authenticate Store Hub streams ([3bd7ae1](https://github.com/johnny4young/puntovivo/commit/3bd7ae1ca31dfea1c54c1859ebe50480d747b85a))
* **receipts:** preserve sale-time display labels ([db2fdf8](https://github.com/johnny4young/puntovivo/commit/db2fdf8f9adec09cc45b8d8cf58723901b923d35))
* **receipts:** preserve sale-time identity ([cebe78a](https://github.com/johnny4young/puntovivo/commit/cebe78ac3a79dc61d30be289bed508ae80705ecc))
* **receipts:** preserve sale-time presentation ([d4dcb7a](https://github.com/johnny4young/puntovivo/commit/d4dcb7afe83477156fc9c2acc26dbc9396125135))
* **receipts:** render Code 128 barcodes ([c928a12](https://github.com/johnny4young/puntovivo/commit/c928a12b891fa5d61a66fd6c516a4b6756195e6d))
* **receipts:** simplify template editing ([7e61bad](https://github.com/johnny4young/puntovivo/commit/7e61bada6d1e95d19fd9e361283036f0f44b8963))
* **receipts:** use templates for runtime printing ([b9e5f06](https://github.com/johnny4young/puntovivo/commit/b9e5f069660d767ccec389e1dc28af43693a86f9))
* **release:** bind desktop candidates to immutable evidence ([456b955](https://github.com/johnny4young/puntovivo/commit/456b955221ce2581011fc9cf2dca281ee03285a2))
* **release:** measure desktop distribution trust instead of declaring it ([259f0b9](https://github.com/johnny4young/puntovivo/commit/259f0b9b388ac1a53fbb5a095e2629d5b9b99813))
* **sales:** day-close ritual with real margin and balanced-streak (ENG-198) ([#139](https://github.com/johnny4young/puntovivo/issues/139)) ([0752509](https://github.com/johnny4young/puntovivo/commit/0752509863833a669b056e05501e0db4a552193e))
* **sales:** iteration-2 band 3 — sell omnibox, cashier pace HUD, shareable day pulse (ENG-203/204/205) ([#150](https://github.com/johnny4young/puntovivo/issues/150)) ([00c4bbb](https://github.com/johnny4young/puntovivo/commit/00c4bbb3874e294080b255a4009742ae62cab3f7))
* **sales:** simplify the first checkout viewport ([abeaa92](https://github.com/johnny4young/puntovivo/commit/abeaa92d70b7320b47b034576d9b6c783200c51d))
* **sales:** tenant-level blind cash close toggle (ENG-194b) ([#137](https://github.com/johnny4young/puntovivo/issues/137)) ([440ac1d](https://github.com/johnny4young/puntovivo/commit/440ac1ddc2dc87dea4c98aa8ef7eb5ba0d803d2b))
* **sales:** tunable expiry discount tiers, radar window selector, and points loyalty ([#151](https://github.com/johnny4young/puntovivo/issues/151)) ([f4ba437](https://github.com/johnny4young/puntovivo/commit/f4ba437f661adb18b1ff19a0489b88d2c48d884f))
* security hardening, tax model, accountant export and the read-only companion ([#209](https://github.com/johnny4young/puntovivo/issues/209)) ([7ec0d8e](https://github.com/johnny4young/puntovivo/commit/7ec0d8efeca6309e8147bf6e027db8b41a51782f))
* **security:** add expiring, machine-verified advisory dispositions ([#204](https://github.com/johnny4young/puntovivo/issues/204)) ([cab906b](https://github.com/johnny4young/puntovivo/commit/cab906b39fbe7c6626014aa4a35dba4346e4af3a))
* **sequentials:** simplify numbering setup ([8107b2e](https://github.com/johnny4young/puntovivo/commit/8107b2e33a4fce84c4725d6de2d089c23091c7fe))
* ship world-class audit wave 2 ([#148](https://github.com/johnny4young/puntovivo/issues/148)) ([3851163](https://github.com/johnny4young/puntovivo/commit/3851163f49956549275fa47bc158919eb8e5a559))
* staff/HR, loss-prevention approvals, serialized inventory, variant matrices, backup, privacy, and onboarding import ([#158](https://github.com/johnny4young/puntovivo/issues/158)) ([b9a4800](https://github.com/johnny4young/puntovivo/commit/b9a480016f3bc114e2b857d94a259cad8d4c1b2b))
* **tables:** migrate DataTable to TanStack Table v9 ([#206](https://github.com/johnny4young/puntovivo/issues/206)) ([dc674b4](https://github.com/johnny4young/puntovivo/commit/dc674b4c9a1201b0151de37e68d820d67ccc65e9))
* **ui:** complete Operator Deck adoption ([4f4a826](https://github.com/johnny4young/puntovivo/commit/4f4a8267bc999b217bb3fbb7494980ac4133cb9f))
* **ui:** establish Operator Deck foundation ([db5bd0e](https://github.com/johnny4young/puntovivo/commit/db5bd0e703d5440b33bf6bccc7e8dad7676dca94))
* **ui:** improve responsive navigation, checkout, and accessibility ([#145](https://github.com/johnny4young/puntovivo/issues/145)) ([6751d8d](https://github.com/johnny4young/puntovivo/commit/6751d8d35f401aaf7d2101472e3d75699b3fc10c))
* **units:** simplify unit creation ([79489f0](https://github.com/johnny4young/puntovivo/commit/79489f04c9f916c7abbfd177b145395cea31da37))
* **vat-rates:** simplify rate creation ([f5dd2d7](https://github.com/johnny4young/puntovivo/commit/f5dd2d77e73d64c4d9f0588627dc1d2efce4098f))
* **website:** add marketing site with i18n, theme and Pages deploy ([7b585cc](https://github.com/johnny4young/puntovivo/commit/7b585cca721b54e6d6cae5fdf92bd5a4a554df94))
* **website:** add secondary pages with client-side routing ([67ba973](https://github.com/johnny4young/puntovivo/commit/67ba9734b729fbee8604635380574b5fc4ef55b3))
* **website:** deep-link the download CTA to the per-OS installer ([d05225b](https://github.com/johnny4young/puntovivo/commit/d05225b895a3dbb48b197bfaf97675447ca26098))
* **website:** pre-render routes to static HTML for SEO ([ebafe37](https://github.com/johnny4young/puntovivo/commit/ebafe378c369dad9f8bec8b2c59c012cf3b6a35d))
* **website:** rewrite content to reflect real project state ([fff7448](https://github.com/johnny4young/puntovivo/commit/fff74486228038985ffe6d187299937d8f63a66f))


### Bug Fixes

* **a11y:** run one axe engine across the unit and browser gates ([#205](https://github.com/johnny4young/puntovivo/issues/205)) ([3c51c50](https://github.com/johnny4young/puntovivo/commit/3c51c50a3bee38541b5162231a252e420099cbd0))
* **auth:** clear rejected refresh cookies ([03028ff](https://github.com/johnny4young/puntovivo/commit/03028ffaebe782f70a10cf128b2ae6c2cc2d06ea))
* **auth:** preserve desktop staff handoff ([b6d50c8](https://github.com/johnny4young/puntovivo/commit/b6d50c8d11177a20ecc45b4ca719b05e6d2f1824))
* **build:** invoke shared compiler portably ([fe36d4e](https://github.com/johnny4young/puntovivo/commit/fe36d4ef65cfaedab4b84ed82ab6663eb046f057))
* **ci:** align pnpm bootstrap version ([b46e1a8](https://github.com/johnny4young/puntovivo/commit/b46e1a8da6b5e9d3c0de1f003a10450ff6e12620))
* **ci:** eliminate hidden validation diagnostics ([e96d3d3](https://github.com/johnny4young/puntovivo/commit/e96d3d333f0e61ec09e60ee27f53f67e91b2949a))
* **ci:** enforce warning-free quality gates ([d32f4a5](https://github.com/johnny4young/puntovivo/commit/d32f4a55d0b80a989495c29a3c008706c0df224e))
* **ci:** fetch path-filter base revision ([78e82db](https://github.com/johnny4young/puntovivo/commit/78e82db2e5c4f616aed31589e5c6058c8929576a))
* **ci:** run standalone pnpm binaries directly ([cb0ba19](https://github.com/johnny4young/puntovivo/commit/cb0ba1977a9e7fa8ac3681eddf4b1e85f5eb05b4))
* **copy:** replace tenant jargon ([65e9ee6](https://github.com/johnny4young/puntovivo/commit/65e9ee68d5744ace86430936874d159bd8d0aba4))
* **customer-catalogs:** localize seeded names ([33c58c1](https://github.com/johnny4young/puntovivo/commit/33c58c1f0a4e6c3089e744b959b52e892280ab10))
* **database:** prove and repair incremental recovery ([#166](https://github.com/johnny4young/puntovivo/issues/166)) ([a95bd48](https://github.com/johnny4young/puntovivo/commit/a95bd48d4fef06f45910894ccfec5fc9de898fc7))
* **database:** reconcile migration tracking drift ([3991f2c](https://github.com/johnny4young/puntovivo/commit/3991f2c1b38bb495d76eb43104d00fae9347e78c))
* **database:** recover materialized migration tracking ([d4a33c1](https://github.com/johnny4young/puntovivo/commit/d4a33c1e6711493d70b9c768afe8565607b10594))
* **db:** publish connections atomically ([e20a6c2](https://github.com/johnny4young/puntovivo/commit/e20a6c25ed34e0178d66fcf2d0b3356d217c0fd7))
* **deps:** hold react-virtual below the flushSync regression, raise the js-yaml floor ([#193](https://github.com/johnny4young/puntovivo/issues/193)) ([266b8a4](https://github.com/johnny4young/puntovivo/commit/266b8a43ba05b48257ff3745319862d6720c3638))
* **deps:** raise transitive security floors ([#186](https://github.com/johnny4young/puntovivo/issues/186)) ([a305e0a](https://github.com/johnny4young/puntovivo/commit/a305e0adcd1896f0dbae815e85e84622c4e47048))
* **desktop:** build a portable zip on every platform via MakerZIP ([a50ac14](https://github.com/johnny4young/puntovivo/commit/a50ac14afa3c1c594bfe167972e5efead123e140))
* **desktop:** build packaged app in CI via electronZipDir ([57910a0](https://github.com/johnny4young/puntovivo/commit/57910a013e24e5d1d4ee75f4db95b9cc09e642e3))
* **desktop:** configure the github publish provider for electron-builder ([03fdf3f](https://github.com/johnny4young/puntovivo/commit/03fdf3f0bf29da7f9816e00cf7fcef34fecce85b))
* **desktop:** copy the native closure flat to stop the CI packaging hang ([3d06554](https://github.com/johnny4young/puntovivo/commit/3d065544207c8e1752ba0f5e17f7a3032c6286b3))
* **desktop:** drop electronZipDir, let @electron/get fetch the packaging electron ([7ac0029](https://github.com/johnny4young/puntovivo/commit/7ac0029e7e6d72c06198d5d45fc16c27bb282eca))
* **desktop:** force exit after make and cap the job runtime ([be93eeb](https://github.com/johnny4young/puntovivo/commit/be93eebb414330efd1377f2bfcf3406b06b90ebd))
* **desktop:** forge cleanup, differential updates, smaller asar, website tests ([#123](https://github.com/johnny4young/puntovivo/issues/123)) ([31292e7](https://github.com/johnny4young/puntovivo/commit/31292e73fba045165b9852e74a90794b4f704197))
* **desktop:** harden cross-platform candidate validation ([1b60a23](https://github.com/johnny4young/puntovivo/commit/1b60a2364b9b39f8bf118421995ded2c70be2d8f))
* **desktop:** honor portal settings variant contract ([b7fa44c](https://github.com/johnny4young/puntovivo/commit/b7fa44c0930e844131a55df17d4d089d3a082589))
* **desktop:** inherit Linux smoke display ([2b300f9](https://github.com/johnny4young/puntovivo/commit/2b300f91ac0c5950925ab84d01c1bcc06e1177ff))
* **desktop:** isolate Linux portal smoke ([b2c941c](https://github.com/johnny4young/puntovivo/commit/b2c941c858b6e94befc3d55e3c1f173f8701c03d))
* **desktop:** keep the event loop alive so CI packaging completes ([d1a1bf0](https://github.com/johnny4young/puntovivo/commit/d1a1bf04b15d9990588886119afa6c268e5d86f3))
* **desktop:** load forge config from plain JS so make resolves makers in CI ([1924842](https://github.com/johnny4young/puntovivo/commit/1924842d8b3dbc8969bb4dddb69302d4be7ceca7))
* **desktop:** make the smoke asar check slash-agnostic on Windows ([98d8e27](https://github.com/johnny4young/puntovivo/commit/98d8e278a3c727425d12c9ca12ae70d8ae1d120b))
* **desktop:** package Electron ABI on every platform ([7929f10](https://github.com/johnny4young/puntovivo/commit/7929f10dc2fcaf98f69fbd6abd448ba59d844748))
* **desktop:** package the native modules vite externalizes ([1d3775f](https://github.com/johnny4young/puntovivo/commit/1d3775fb84fc7d17d2958150ce650e9a72a2748a))
* **desktop:** pin a flat electron-builder artifactName ([29b3025](https://github.com/johnny4young/puntovivo/commit/29b3025ecb118f3324c4287b73eae6cc12171a07))
* **desktop:** rebuild only ABI-sensitive native addon ([9dcf04e](https://github.com/johnny4young/puntovivo/commit/9dcf04e69729ca133c89c508c11737cd3e62e744))
* **desktop:** resolve the smoke repo root with fileURLToPath on Windows ([316d058](https://github.com/johnny4young/puntovivo/commit/316d058488d72b45f81fe6f483ca6cf2765caccb))
* **desktop:** run native rebuild without shell shims ([0681885](https://github.com/johnny4young/puntovivo/commit/0681885a169b1410ee901d03baea3db5025115ad))
* **desktop:** serve the packaged renderer from a secure origin ([fa3e37b](https://github.com/johnny4young/puntovivo/commit/fa3e37bb2a371b2bdafa18e9923248ae256352ad))
* **desktop:** skip @electron/get's hanging SHASUMS download in CI ([705f265](https://github.com/johnny4young/puntovivo/commit/705f265f3e2c8754c979f3d71d0dfbeb34bb2d08))
* **desktop:** stop electron-builder from auto-publishing on CI ([2de712f](https://github.com/johnny4young/puntovivo/commit/2de712f306ed2e5652886373ff4c9d19a3466685))
* **desktop:** upload the desktop zip via gh from bash on every runner ([fe1c5f3](https://github.com/johnny4young/puntovivo/commit/fe1c5f3d7076fc10be36a5f641be9e39b8643f7c))
* **e2e:** stop leaking packaged app processes and racing the login redirect ([84d4570](https://github.com/johnny4young/puntovivo/commit/84d457065ba081b68a7161497564fc7c0dfc32cd))
* **errors:** interpolate server error details instead of showing the template ([161c96b](https://github.com/johnny4young/puntovivo/commit/161c96b235d2bef326fc37e804cd18f6e9e5c198))
* **fiscal:** keep demo proof local ([4675b1d](https://github.com/johnny4young/puntovivo/commit/4675b1d6c9a6d4f37898a2da283620125eb98090))
* harden runtime, search and release tooling ([2618096](https://github.com/johnny4young/puntovivo/commit/261809670eb9d6ac74c1b0fa3cb6417473de5e95))
* **perf:** extend lighthouse sampling only on undecidable score spreads ([#203](https://github.com/johnny4young/puntovivo/issues/203)) ([38bc867](https://github.com/johnny4young/puntovivo/commit/38bc86740cb2e26069e74bbd40cce3a1f4016bba))
* **peripherals:** use plain device language ([26e7383](https://github.com/johnny4young/puntovivo/commit/26e73832c19cb0c5959f0f59a863d3ffae2483c2))
* **products:** protect unsaved product drafts ([4ffed31](https://github.com/johnny4young/puntovivo/commit/4ffed31f92ff7dde4fac5ca2cac42e3c69d699f1))
* **realtime:** authenticate the status endpoint, and lighten the entry chunk ([#212](https://github.com/johnny4young/puntovivo/issues/212)) ([fef4021](https://github.com/johnny4young/puntovivo/commit/fef4021f172db3aec6f5d9ae7282ea29a2450876))
* **realtime:** authorize the SSE channel, and close the day on the companion ([#210](https://github.com/johnny4young/puntovivo/issues/210)) ([e5c3e5f](https://github.com/johnny4young/puntovivo/commit/e5c3e5f6edc32bf770774bcade017c640d5d8641))
* **receipts:** bound receipt image capture ([c390077](https://github.com/johnny4young/puntovivo/commit/c390077a5261e7cd75e3ec368f178e871603dd77))
* **receipts:** fit previews to the viewport ([3a7c930](https://github.com/johnny4young/puntovivo/commit/3a7c93070eaff46e421c33a86751287c6150786a))
* **receipts:** localize customer-facing labels ([8ac54b4](https://github.com/johnny4young/puntovivo/commit/8ac54b49f66f4d6de42e7eca83c8af3b88e9fbde))
* **receipts:** localize template timestamps ([8730916](https://github.com/johnny4young/puntovivo/commit/8730916bf1a1256094f4df89158fb6b2cd1a3c7a))
* **receipts:** protect unsaved template changes ([75ad766](https://github.com/johnny4young/puntovivo/commit/75ad76665c3241ea999746f9c0fe025e612479de))
* **receipts:** use plain template language ([6d9b01e](https://github.com/johnny4young/puntovivo/commit/6d9b01e91c4a0afa12e8225312711e1141b25e06))
* **release:** close phase 1 validation gaps ([eae6d5a](https://github.com/johnny4young/puntovivo/commit/eae6d5ac3f3ce52ce0b8302ffa5caf08adc8b393))
* **release:** correct web-job cache note and harden the desktop upload step ([#125](https://github.com/johnny4young/puntovivo/issues/125)) ([61dfc50](https://github.com/johnny4young/puntovivo/commit/61dfc50f51a5de929cf98ea8f8fffb973215f4e1))
* **release:** make desktop smoke teardown hermetic ([89ed462](https://github.com/johnny4young/puntovivo/commit/89ed462254080d6e09cfae43f5376c46f9bc55e9))
* **release:** map Linux artifact architecture ([0034569](https://github.com/johnny4young/puntovivo/commit/0034569c769d5794f4c8dc8799e82c632664978b))
* **release:** require packaged runtime smoke ([5579f7f](https://github.com/johnny4young/puntovivo/commit/5579f7f248d216bfc22bfc9d0bc7380c45d93459))
* **release:** stabilize cross-platform runtime smoke ([b9d3328](https://github.com/johnny4young/puntovivo/commit/b9d332809bf33c3a88e3a14ceadfc2650fe98b6e))
* **release:** stop pinning the app version in recovery evidence tests ([#189](https://github.com/johnny4young/puntovivo/issues/189)) ([a25e09b](https://github.com/johnny4young/puntovivo/commit/a25e09b8e10daf9adea7bdd802ca47cb17d56cf0))
* **reliability:** stabilize release baseline ([073fb8f](https://github.com/johnny4young/puntovivo/commit/073fb8ff119a28e125ecc6d81e5342bf2f0324a2))
* **sales:** defer closed overlay bundles ([73f03a9](https://github.com/johnny4young/puntovivo/commit/73f03a98eb17e4cd0047c24106897fe039e812da))
* **sales:** harden day-close summary access ([#141](https://github.com/johnny4young/puntovivo/issues/141)) ([3bd6160](https://github.com/johnny4young/puntovivo/commit/3bd6160820de916b3d7d4900b70190e2f74074b0))
* **sales:** isolate secondary query observers ([c60d25a](https://github.com/johnny4young/puntovivo/commit/c60d25a4e9fe55f0a21d78619cda75812a914bea))
* **sales:** remove first-paint query contention ([262f690](https://github.com/johnny4young/puntovivo/commit/262f6905fd318826294393d4bc7983aaa48aa671))
* **sales:** stabilize the performance gate ([076d224](https://github.com/johnny4young/puntovivo/commit/076d2248da8ed4bc2d10222ee54ea6675e1a4d20))
* **server:** clean failed bootstrap resources ([795f0c6](https://github.com/johnny4young/puntovivo/commit/795f0c690d88db9d8d79a58c333e2bf936552a19))
* **server:** drain workers before database close ([7b0b111](https://github.com/johnny4young/puntovivo/commit/7b0b111f85886362041118b8a8ae788b2834b2db))
* **web:** batch virtualizer updates on React 19 ([6a18ac0](https://github.com/johnny4young/puntovivo/commit/6a18ac05b784540ce1cd12b1026dc1547e56715f))
* **web:** harden long-shift renderer lifecycles ([8f60065](https://github.com/johnny4young/puntovivo/commit/8f600655157e3a917b2e1a45c94aacde9ba4819e))
* **web:** move Electron helper into runtime module ([93f5632](https://github.com/johnny4young/puntovivo/commit/93f5632ee2bd465d2f8ebbebc547c336b2c57658))
* **web:** server-side customer search, resilient credit-balance read, sticky virtualised header ([#153](https://github.com/johnny4young/puntovivo/issues/153)) ([c9b4a43](https://github.com/johnny4young/puntovivo/commit/c9b4a43e5826a99dc05650f943340f1a81c64332))
* **website:** add favicon so the browser tab shows the Puntovivo logo ([1002cdc](https://github.com/johnny4young/puntovivo/commit/1002cdc6ae2fe2f7c7e708677d5a56fc5193cce2))
* **website:** patch standalone build dependencies ([0e818fc](https://github.com/johnny4young/puntovivo/commit/0e818fcb277636d5f19194968716a724a7449eef))
* **website:** resolve nav and footer anchor links 404 under the Pages base ([5af4793](https://github.com/johnny4young/puntovivo/commit/5af47932c16076ee5e455abc7bd4f1f28678d909))
* **web:** translate shared components, drop dead locale fields, gate the migrations-bundle guard ([#154](https://github.com/johnny4young/puntovivo/issues/154)) ([6c250fe](https://github.com/johnny4young/puntovivo/commit/6c250fe9df1bf7a40aaff7fed8bfeb61f47dd8b7))


### Performance

* **desktop:** enforce operational continuity ([d51514f](https://github.com/johnny4young/puntovivo/commit/d51514f513a462334f0196a7f0ffd181d6143cc9))
* **inventory:** materialize the per-product stock rollup via 0008 triggers (ENG-197) ([#138](https://github.com/johnny4young/puntovivo/issues/138)) ([53b6438](https://github.com/johnny4young/puntovivo/commit/53b643808b3a2a97d78731332d49765bfd1925db))
* **products:** add tenant-safe FTS search ([0cf95b5](https://github.com/johnny4young/puntovivo/commit/0cf95b53351728b6250712f4daeceb1670b6863b))
* **products:** bound semantic search candidates ([98826f1](https://github.com/johnny4young/puntovivo/commit/98826f19a9dd81f4abf2f23f1a092e52c6dec05c))
* **products:** index exact code search ([6a8b5d4](https://github.com/johnny4young/puntovivo/commit/6a8b5d4bc9719b08ab50067a5d46b37823679e9b))
* **search:** benchmark and compact product vectors ([7f4c360](https://github.com/johnny4young/puntovivo/commit/7f4c360b5986c493d1fe1a38526ee9fe962036b6))
* **server:** enforce store-scale read profile ([6129801](https://github.com/johnny4young/puntovivo/commit/6129801600dd0f07f716e94fef0344b92364d43b))


### Refactors

* **ai:** migrate provider contracts to AI SDK 7 ([#144](https://github.com/johnny4young/puntovivo/issues/144)) ([234b09b](https://github.com/johnny4young/puntovivo/commit/234b09b616d1d581c8d08bfe4415b95ebe1e2d26))
* **repo:** publish clean project baseline ([fc7839e](https://github.com/johnny4young/puntovivo/commit/fc7839ef4851085465b3196c2c166bb28a3cdc9f))
* **website:** rebuild the marketing site on Astro without a client framework ([0413d72](https://github.com/johnny4young/puntovivo/commit/0413d72821f18838ebc93388b0681a1d5c25983e))

## [1.12.0](https://github.com/johnny4young/puntovivo/compare/v1.11.0...v1.12.0) (2026-08-29)


### Features

* complete post-212 autonomous hardening ([#213](https://github.com/johnny4young/puntovivo/issues/213)) ([df8cb69](https://github.com/johnny4young/puntovivo/commit/df8cb6906acf2c0dcad648a8826e804aeddcc3c3))


### Bug Fixes

* **realtime:** authenticate the status endpoint, and lighten the entry chunk ([#212](https://github.com/johnny4young/puntovivo/issues/212)) ([fef4021](https://github.com/johnny4young/puntovivo/commit/fef4021f172db3aec6f5d9ae7282ea29a2450876))
* **realtime:** authorize the SSE channel, and close the day on the companion ([#210](https://github.com/johnny4young/puntovivo/issues/210)) ([e5c3e5f](https://github.com/johnny4young/puntovivo/commit/e5c3e5f6edc32bf770774bcade017c640d5d8641))

## [1.11.0](https://github.com/johnny4young/puntovivo/compare/v1.10.2...v1.11.0) (2026-08-25)


### Features

* **desktop:** evaluate Electron 43 runtime on the 43.4.1 line ([#208](https://github.com/johnny4young/puntovivo/issues/208)) ([56f40f7](https://github.com/johnny4young/puntovivo/commit/56f40f7301b80e33044c94f3ae718fcb756cf7d1))
* **fonts:** self-host font families, drop the font CDN, realign types node ([#201](https://github.com/johnny4young/puntovivo/issues/201)) ([7a72fdd](https://github.com/johnny4young/puntovivo/commit/7a72fdd68841b95b427559529c55cc65c8d102f0))
* security hardening, tax model, accountant export and the read-only companion ([#209](https://github.com/johnny4young/puntovivo/issues/209)) ([7ec0d8e](https://github.com/johnny4young/puntovivo/commit/7ec0d8efeca6309e8147bf6e027db8b41a51782f))
* **security:** add expiring, machine-verified advisory dispositions ([#204](https://github.com/johnny4young/puntovivo/issues/204)) ([cab906b](https://github.com/johnny4young/puntovivo/commit/cab906b39fbe7c6626014aa4a35dba4346e4af3a))
* **tables:** migrate DataTable to TanStack Table v9 ([#206](https://github.com/johnny4young/puntovivo/issues/206)) ([dc674b4](https://github.com/johnny4young/puntovivo/commit/dc674b4c9a1201b0151de37e68d820d67ccc65e9))


### Bug Fixes

* **a11y:** run one axe engine across the unit and browser gates ([#205](https://github.com/johnny4young/puntovivo/issues/205)) ([3c51c50](https://github.com/johnny4young/puntovivo/commit/3c51c50a3bee38541b5162231a252e420099cbd0))
* **perf:** extend lighthouse sampling only on undecidable score spreads ([#203](https://github.com/johnny4young/puntovivo/issues/203)) ([38bc867](https://github.com/johnny4young/puntovivo/commit/38bc86740cb2e26069e74bbd40cce3a1f4016bba))

## [1.10.2](https://github.com/johnny4young/puntovivo/compare/v1.10.1...v1.10.2) (2026-08-13)


### Bug Fixes

* **ci:** run standalone pnpm binaries directly ([cb0ba19](https://github.com/johnny4young/puntovivo/commit/cb0ba1977a9e7fa8ac3681eddf4b1e85f5eb05b4))
* **db:** publish connections atomically ([e20a6c2](https://github.com/johnny4young/puntovivo/commit/e20a6c25ed34e0178d66fcf2d0b3356d217c0fd7))
* harden runtime, search and release tooling ([2618096](https://github.com/johnny4young/puntovivo/commit/261809670eb9d6ac74c1b0fa3cb6417473de5e95))
* **receipts:** bound receipt image capture ([c390077](https://github.com/johnny4young/puntovivo/commit/c390077a5261e7cd75e3ec368f178e871603dd77))
* **server:** clean failed bootstrap resources ([795f0c6](https://github.com/johnny4young/puntovivo/commit/795f0c690d88db9d8d79a58c333e2bf936552a19))
* **server:** drain workers before database close ([7b0b111](https://github.com/johnny4young/puntovivo/commit/7b0b111f85886362041118b8a8ae788b2834b2db))
* **web:** batch virtualizer updates on React 19 ([6a18ac0](https://github.com/johnny4young/puntovivo/commit/6a18ac05b784540ce1cd12b1026dc1547e56715f))
* **web:** harden long-shift renderer lifecycles ([8f60065](https://github.com/johnny4young/puntovivo/commit/8f600655157e3a917b2e1a45c94aacde9ba4819e))
* **web:** move Electron helper into runtime module ([93f5632](https://github.com/johnny4young/puntovivo/commit/93f5632ee2bd465d2f8ebbebc547c336b2c57658))
* **website:** patch standalone build dependencies ([0e818fc](https://github.com/johnny4young/puntovivo/commit/0e818fcb277636d5f19194968716a724a7449eef))


### Performance

* **products:** add tenant-safe FTS search ([0cf95b5](https://github.com/johnny4young/puntovivo/commit/0cf95b53351728b6250712f4daeceb1670b6863b))
* **products:** bound semantic search candidates ([98826f1](https://github.com/johnny4young/puntovivo/commit/98826f19a9dd81f4abf2f23f1a092e52c6dec05c))
* **products:** index exact code search ([6a8b5d4](https://github.com/johnny4young/puntovivo/commit/6a8b5d4bc9719b08ab50067a5d46b37823679e9b))
* **search:** benchmark and compact product vectors ([7f4c360](https://github.com/johnny4young/puntovivo/commit/7f4c360b5986c493d1fe1a38526ee9fe962036b6))

## [1.10.1](https://github.com/johnny4young/puntovivo/compare/v1.10.0...v1.10.1) (2026-08-08)


### Bug Fixes

* **deps:** hold react-virtual below the flushSync regression, raise the js-yaml floor ([#193](https://github.com/johnny4young/puntovivo/issues/193)) ([266b8a4](https://github.com/johnny4young/puntovivo/commit/266b8a43ba05b48257ff3745319862d6720c3638))

## [1.10.0](https://github.com/johnny4young/puntovivo/compare/v1.9.0...v1.10.0) (2026-08-05)


### Features

* deliver the validated operations and recovery wave ([#181](https://github.com/johnny4young/puntovivo/issues/181)) ([b6430f1](https://github.com/johnny4young/puntovivo/commit/b6430f11542802fa90f52a20d115fc771c0bc5cd))


### Bug Fixes

* **deps:** raise transitive security floors ([#186](https://github.com/johnny4young/puntovivo/issues/186)) ([a305e0a](https://github.com/johnny4young/puntovivo/commit/a305e0adcd1896f0dbae815e85e84622c4e47048))
* **release:** stop pinning the app version in recovery evidence tests ([#189](https://github.com/johnny4young/puntovivo/issues/189)) ([a25e09b](https://github.com/johnny4young/puntovivo/commit/a25e09b8e10daf9adea7bdd802ca47cb17d56cf0))

## [1.9.0](https://github.com/johnny4young/puntovivo/compare/v1.8.1...v1.9.0) (2026-08-01)


### Features

* **approvals:** approve checkout inline ([d0c92bb](https://github.com/johnny4young/puntovivo/commit/d0c92bba8556b9463f615a593cf92c334bfdc0b2))
* **auth:** renew Store Hub sessions ([e258912](https://github.com/johnny4young/puntovivo/commit/e2589126945bcb28a7515042410ad876d054bdc2))
* **categories:** simplify category creation ([14283e4](https://github.com/johnny4young/puntovivo/commit/14283e4cd8d87d5245c72393f89e44529ca1ebb5))
* **company:** add guided business setup ([498ddde](https://github.com/johnny4young/puntovivo/commit/498ddde0f9452063b79b97e702338549aaa49fbe))
* **customer-catalogs:** simplify fiscal setup ([af07d63](https://github.com/johnny4young/puntovivo/commit/af07d636f069983d24e51ebcd0428a7d0e5e8145))
* **customers:** simplify customer creation ([583e159](https://github.com/johnny4young/puntovivo/commit/583e15988ae3873a0a582a3b80023b5b65b9de77))
* **design-system:** add task-oriented primitives ([d2ca234](https://github.com/johnny4young/puntovivo/commit/d2ca234c9f697fcb66cd5e4f5656bb05751aca93))
* **design-system:** complete task-oriented surfaces ([cab23e5](https://github.com/johnny4young/puntovivo/commit/cab23e51c7646d6384fca1640e19a6f668fb505b))
* **geography:** guide location setup ([e348862](https://github.com/johnny4young/puntovivo/commit/e348862495ca41aa549ed064aae9e17e349fa36e))
* **inventory:** audit stock transfers ([c92bed7](https://github.com/johnny4young/puntovivo/commit/c92bed73132f094d2cd769571d10980b0b700b74))
* **locations:** simplify location creation ([39dea1b](https://github.com/johnny4young/puntovivo/commit/39dea1b9c7c1d6be5e0d6c04f561b68e7e5e9245))
* **navigation:** add task-first experience layer ([0434274](https://github.com/johnny4young/puntovivo/commit/0434274fff947c74e1b69811f0bcb7bb5ce3a6e5))
* **navigation:** simplify advanced tools ([6155304](https://github.com/johnny4young/puntovivo/commit/61553049d34c9dc69ba4a34e12158f63952bc914))
* **observability:** add privacy-safe task measurement ([af49675](https://github.com/johnny4young/puntovivo/commit/af496750e99f6ae549c5ec31168d61fc14b82462))
* **observability:** measure real payment recovery ([fc88826](https://github.com/johnny4young/puntovivo/commit/fc888268e086582adfdbc905b2e63c51d3e4f169))
* **operations:** add emergency recovery playbooks ([9b3beff](https://github.com/johnny4young/puntovivo/commit/9b3beff42a660618e34fec079b38192cb23331a6))
* **operations:** establish recovery ownership ([78f2f3f](https://github.com/johnny4young/puntovivo/commit/78f2f3f9ceb06180f8f3b78c908242bd8fa0f4fc))
* **operations:** focus recovery handoffs ([75467b8](https://github.com/johnny4young/puntovivo/commit/75467b8d7a9d4c940072fcb2bac0103435bee5d6))
* **operations:** simplify recovery guidance ([f2c2bbd](https://github.com/johnny4young/puntovivo/commit/f2c2bbd674d19daa989888ed932f99ca26447afc))
* **products:** add progressive quick creation ([98fa1b8](https://github.com/johnny4young/puntovivo/commit/98fa1b800bada7b481a854adde7d951fcab112a9))
* **providers:** simplify provider creation ([6051f8a](https://github.com/johnny4young/puntovivo/commit/6051f8aa81d1e5e7f097255faacca6404a6a3bcd))
* **purchases:** audit inventory receipts ([5b58a22](https://github.com/johnny4young/puntovivo/commit/5b58a22bdba21a6fac8cd3b6354b692661b4f5c5))
* **realtime:** authenticate Store Hub streams ([3bd7ae1](https://github.com/johnny4young/puntovivo/commit/3bd7ae1ca31dfea1c54c1859ebe50480d747b85a))
* **receipts:** preserve sale-time display labels ([db2fdf8](https://github.com/johnny4young/puntovivo/commit/db2fdf8f9adec09cc45b8d8cf58723901b923d35))
* **receipts:** preserve sale-time identity ([cebe78a](https://github.com/johnny4young/puntovivo/commit/cebe78ac3a79dc61d30be289bed508ae80705ecc))
* **receipts:** preserve sale-time presentation ([d4dcb7a](https://github.com/johnny4young/puntovivo/commit/d4dcb7afe83477156fc9c2acc26dbc9396125135))
* **receipts:** render Code 128 barcodes ([c928a12](https://github.com/johnny4young/puntovivo/commit/c928a12b891fa5d61a66fd6c516a4b6756195e6d))
* **receipts:** simplify template editing ([7e61bad](https://github.com/johnny4young/puntovivo/commit/7e61bada6d1e95d19fd9e361283036f0f44b8963))
* **receipts:** use templates for runtime printing ([b9e5f06](https://github.com/johnny4young/puntovivo/commit/b9e5f069660d767ccec389e1dc28af43693a86f9))
* **release:** bind desktop candidates to immutable evidence ([456b955](https://github.com/johnny4young/puntovivo/commit/456b955221ce2581011fc9cf2dca281ee03285a2))
* **release:** measure desktop distribution trust instead of declaring it ([259f0b9](https://github.com/johnny4young/puntovivo/commit/259f0b9b388ac1a53fbb5a095e2629d5b9b99813))
* **sales:** simplify the first checkout viewport ([abeaa92](https://github.com/johnny4young/puntovivo/commit/abeaa92d70b7320b47b034576d9b6c783200c51d))
* **sequentials:** simplify numbering setup ([8107b2e](https://github.com/johnny4young/puntovivo/commit/8107b2e33a4fce84c4725d6de2d089c23091c7fe))
* **ui:** complete Operator Deck adoption ([4f4a826](https://github.com/johnny4young/puntovivo/commit/4f4a8267bc999b217bb3fbb7494980ac4133cb9f))
* **ui:** establish Operator Deck foundation ([db5bd0e](https://github.com/johnny4young/puntovivo/commit/db5bd0e703d5440b33bf6bccc7e8dad7676dca94))
* **units:** simplify unit creation ([79489f0](https://github.com/johnny4young/puntovivo/commit/79489f04c9f916c7abbfd177b145395cea31da37))
* **vat-rates:** simplify rate creation ([f5dd2d7](https://github.com/johnny4young/puntovivo/commit/f5dd2d77e73d64c4d9f0588627dc1d2efce4098f))


### Bug Fixes

* **auth:** clear rejected refresh cookies ([03028ff](https://github.com/johnny4young/puntovivo/commit/03028ffaebe782f70a10cf128b2ae6c2cc2d06ea))
* **auth:** preserve desktop staff handoff ([b6d50c8](https://github.com/johnny4young/puntovivo/commit/b6d50c8d11177a20ecc45b4ca719b05e6d2f1824))
* **ci:** align pnpm bootstrap version ([b46e1a8](https://github.com/johnny4young/puntovivo/commit/b46e1a8da6b5e9d3c0de1f003a10450ff6e12620))
* **ci:** eliminate hidden validation diagnostics ([e96d3d3](https://github.com/johnny4young/puntovivo/commit/e96d3d333f0e61ec09e60ee27f53f67e91b2949a))
* **ci:** enforce warning-free quality gates ([d32f4a5](https://github.com/johnny4young/puntovivo/commit/d32f4a55d0b80a989495c29a3c008706c0df224e))
* **ci:** fetch path-filter base revision ([78e82db](https://github.com/johnny4young/puntovivo/commit/78e82db2e5c4f616aed31589e5c6058c8929576a))
* **copy:** replace tenant jargon ([65e9ee6](https://github.com/johnny4young/puntovivo/commit/65e9ee68d5744ace86430936874d159bd8d0aba4))
* **customer-catalogs:** localize seeded names ([33c58c1](https://github.com/johnny4young/puntovivo/commit/33c58c1f0a4e6c3089e744b959b52e892280ab10))
* **database:** prove and repair incremental recovery ([#166](https://github.com/johnny4young/puntovivo/issues/166)) ([a95bd48](https://github.com/johnny4young/puntovivo/commit/a95bd48d4fef06f45910894ccfec5fc9de898fc7))
* **database:** reconcile migration tracking drift ([3991f2c](https://github.com/johnny4young/puntovivo/commit/3991f2c1b38bb495d76eb43104d00fae9347e78c))
* **database:** recover materialized migration tracking ([d4a33c1](https://github.com/johnny4young/puntovivo/commit/d4a33c1e6711493d70b9c768afe8565607b10594))
* **desktop:** harden cross-platform candidate validation ([1b60a23](https://github.com/johnny4young/puntovivo/commit/1b60a2364b9b39f8bf118421995ded2c70be2d8f))
* **desktop:** honor portal settings variant contract ([b7fa44c](https://github.com/johnny4young/puntovivo/commit/b7fa44c0930e844131a55df17d4d089d3a082589))
* **desktop:** inherit Linux smoke display ([2b300f9](https://github.com/johnny4young/puntovivo/commit/2b300f91ac0c5950925ab84d01c1bcc06e1177ff))
* **desktop:** isolate Linux portal smoke ([b2c941c](https://github.com/johnny4young/puntovivo/commit/b2c941c858b6e94befc3d55e3c1f173f8701c03d))
* **desktop:** package Electron ABI on every platform ([7929f10](https://github.com/johnny4young/puntovivo/commit/7929f10dc2fcaf98f69fbd6abd448ba59d844748))
* **desktop:** rebuild only ABI-sensitive native addon ([9dcf04e](https://github.com/johnny4young/puntovivo/commit/9dcf04e69729ca133c89c508c11737cd3e62e744))
* **desktop:** run native rebuild without shell shims ([0681885](https://github.com/johnny4young/puntovivo/commit/0681885a169b1410ee901d03baea3db5025115ad))
* **desktop:** serve the packaged renderer from a secure origin ([fa3e37b](https://github.com/johnny4young/puntovivo/commit/fa3e37bb2a371b2bdafa18e9923248ae256352ad))
* **e2e:** stop leaking packaged app processes and racing the login redirect ([84d4570](https://github.com/johnny4young/puntovivo/commit/84d457065ba081b68a7161497564fc7c0dfc32cd))
* **errors:** interpolate server error details instead of showing the template ([161c96b](https://github.com/johnny4young/puntovivo/commit/161c96b235d2bef326fc37e804cd18f6e9e5c198))
* **fiscal:** keep demo proof local ([4675b1d](https://github.com/johnny4young/puntovivo/commit/4675b1d6c9a6d4f37898a2da283620125eb98090))
* **peripherals:** use plain device language ([26e7383](https://github.com/johnny4young/puntovivo/commit/26e73832c19cb0c5959f0f59a863d3ffae2483c2))
* **products:** protect unsaved product drafts ([4ffed31](https://github.com/johnny4young/puntovivo/commit/4ffed31f92ff7dde4fac5ca2cac42e3c69d699f1))
* **receipts:** fit previews to the viewport ([3a7c930](https://github.com/johnny4young/puntovivo/commit/3a7c93070eaff46e421c33a86751287c6150786a))
* **receipts:** localize customer-facing labels ([8ac54b4](https://github.com/johnny4young/puntovivo/commit/8ac54b49f66f4d6de42e7eca83c8af3b88e9fbde))
* **receipts:** localize template timestamps ([8730916](https://github.com/johnny4young/puntovivo/commit/8730916bf1a1256094f4df89158fb6b2cd1a3c7a))
* **receipts:** protect unsaved template changes ([75ad766](https://github.com/johnny4young/puntovivo/commit/75ad76665c3241ea999746f9c0fe025e612479de))
* **receipts:** use plain template language ([6d9b01e](https://github.com/johnny4young/puntovivo/commit/6d9b01e91c4a0afa12e8225312711e1141b25e06))
* **release:** close phase 1 validation gaps ([eae6d5a](https://github.com/johnny4young/puntovivo/commit/eae6d5ac3f3ce52ce0b8302ffa5caf08adc8b393))
* **release:** make desktop smoke teardown hermetic ([89ed462](https://github.com/johnny4young/puntovivo/commit/89ed462254080d6e09cfae43f5376c46f9bc55e9))
* **release:** map Linux artifact architecture ([0034569](https://github.com/johnny4young/puntovivo/commit/0034569c769d5794f4c8dc8799e82c632664978b))
* **release:** require packaged runtime smoke ([5579f7f](https://github.com/johnny4young/puntovivo/commit/5579f7f248d216bfc22bfc9d0bc7380c45d93459))
* **release:** stabilize cross-platform runtime smoke ([b9d3328](https://github.com/johnny4young/puntovivo/commit/b9d332809bf33c3a88e3a14ceadfc2650fe98b6e))
* **reliability:** stabilize release baseline ([073fb8f](https://github.com/johnny4young/puntovivo/commit/073fb8ff119a28e125ecc6d81e5342bf2f0324a2))
* **sales:** defer closed overlay bundles ([73f03a9](https://github.com/johnny4young/puntovivo/commit/73f03a98eb17e4cd0047c24106897fe039e812da))
* **sales:** isolate secondary query observers ([c60d25a](https://github.com/johnny4young/puntovivo/commit/c60d25a4e9fe55f0a21d78619cda75812a914bea))
* **sales:** remove first-paint query contention ([262f690](https://github.com/johnny4young/puntovivo/commit/262f6905fd318826294393d4bc7983aaa48aa671))
* **sales:** stabilize the performance gate ([076d224](https://github.com/johnny4young/puntovivo/commit/076d2248da8ed4bc2d10222ee54ea6675e1a4d20))


### Performance

* **desktop:** enforce operational continuity ([d51514f](https://github.com/johnny4young/puntovivo/commit/d51514f513a462334f0196a7f0ffd181d6143cc9))
* **server:** enforce store-scale read profile ([6129801](https://github.com/johnny4young/puntovivo/commit/6129801600dd0f07f716e94fef0344b92364d43b))


### Refactors

* **website:** rebuild the marketing site on Astro without a client framework ([0413d72](https://github.com/johnny4young/puntovivo/commit/0413d72821f18838ebc93388b0681a1d5c25983e))

## [1.8.1](https://github.com/johnny4young/puntovivo/compare/v1.8.0...v1.8.1) (2026-07-20)


### Bug Fixes

* **build:** invoke shared compiler portably ([fe36d4e](https://github.com/johnny4young/puntovivo/commit/fe36d4ef65cfaedab4b84ed82ab6663eb046f057))

## [1.8.0](https://github.com/johnny4young/puntovivo/compare/v1.7.0...v1.8.0) (2026-07-19)

### Features

- Staff attendance, breaks, overtime classification, and payroll/accounting
  evidence exports.
- Loss-prevention approvals and operator-facing review workflows.
- Serialized inventory, warranty lookup, and product variant matrices.
- Encrypted backup protection, restore drills, scheduled snapshots, and
  S3-compatible cloud-vault upload.
- Launch imports, customer privacy disposition, and retention controls.

These capabilities were merged in
[#158](https://github.com/johnny4young/puntovivo/pull/158).

## [1.7.0](https://github.com/johnny4young/puntovivo/compare/v1.6.0...v1.7.0) (2026-07-19)

### Features

- **loyalty:** admin program card, customer ledger panel, and draft-completion customer attach ([#152](https://github.com/johnny4young/puntovivo/issues/152)) ([1aeecee](https://github.com/johnny4young/puntovivo/commit/1aeecee76a8d6180ebbbabe9e2a95ee2182297bd))
- NIT verification digit, vertical presets, schema-downgrade guard, and website SEO/lead capture ([#157](https://github.com/johnny4young/puntovivo/issues/157)) ([af2dedc](https://github.com/johnny4young/puntovivo/commit/af2dedc6d017c0fd3afbffe9792e849b5bee7d23))
- **sales:** sell omnibox, cashier pace HUD, and shareable day pulse ([#150](https://github.com/johnny4young/puntovivo/issues/150)) ([00c4bbb](https://github.com/johnny4young/puntovivo/commit/00c4bbb3874e294080b255a4009742ae62cab3f7))
- **sales:** tunable expiry discount tiers, radar window selector, and points loyalty ([#151](https://github.com/johnny4young/puntovivo/issues/151)) ([f4ba437](https://github.com/johnny4young/puntovivo/commit/f4ba437f661adb18b1ff19a0489b88d2c48d884f))

### Bug Fixes

- **web:** server-side customer search, resilient credit-balance read, sticky virtualised header ([#153](https://github.com/johnny4young/puntovivo/issues/153)) ([c9b4a43](https://github.com/johnny4young/puntovivo/commit/c9b4a43e5826a99dc05650f943340f1a81c64332))
- **web:** translate shared components, drop dead locale fields, gate the migrations-bundle guard ([#154](https://github.com/johnny4young/puntovivo/issues/154)) ([6c250fe](https://github.com/johnny4young/puntovivo/commit/6c250fe9df1bf7a40aaff7fed8bfeb61f47dd8b7))

## [1.6.0](https://github.com/johnny4young/puntovivo/compare/v1.5.1...v1.6.0) (2026-07-12)

### Features

- ship world-class audit wave 2 ([#148](https://github.com/johnny4young/puntovivo/issues/148)) ([3851163](https://github.com/johnny4young/puntovivo/commit/3851163f49956549275fa47bc158919eb8e5a559))

## [1.5.1](https://github.com/johnny4young/puntovivo/compare/v1.5.0...v1.5.1) (2026-07-11)

### Refactors

- **ai:** migrate provider contracts to AI SDK 7 ([#144](https://github.com/johnny4young/puntovivo/issues/144)) ([234b09b](https://github.com/johnny4young/puntovivo/commit/234b09b616d1d581c8d08bfe4415b95ebe1e2d26))

## [1.5.0](https://github.com/johnny4young/puntovivo/compare/v1.4.0...v1.5.0) (2026-07-11)

### Features

- **ui:** improve responsive navigation, checkout, and accessibility ([#145](https://github.com/johnny4young/puntovivo/issues/145)) ([6751d8d](https://github.com/johnny4young/puntovivo/commit/6751d8d35f401aaf7d2101472e3d75699b3fc10c))

## [1.4.0](https://github.com/johnny4young/puntovivo/compare/v1.3.0...v1.4.0) (2026-07-10)

### Features

- **inventory:** actionable expiry radar with audited discount suggestions and POS badge ([#140](https://github.com/johnny4young/puntovivo/issues/140)) ([a564fdd](https://github.com/johnny4young/puntovivo/commit/a564fddded2f0fe878b83c3b6e4732bf54517bb4))
- lot sync fix, checkout sounds, live cash semaphore, margin traffic light, and property tests ([#134](https://github.com/johnny4young/puntovivo/issues/134)) ([09c020f](https://github.com/johnny4young/puntovivo/commit/09c020fdb03f3b8177263c6b1b6b456e90e2e769))
- **sales:** day-close ritual with real margin and balanced streak ([#139](https://github.com/johnny4young/puntovivo/issues/139)) ([0752509](https://github.com/johnny4young/puntovivo/commit/0752509863833a669b056e05501e0db4a552193e))
- **sales:** tenant-level blind cash close toggle ([#137](https://github.com/johnny4young/puntovivo/issues/137)) ([440ac1d](https://github.com/johnny4young/puntovivo/commit/440ac1ddc2dc87dea4c98aa8ef7eb5ba0d803d2b))

### Bug Fixes

- **sales:** harden day-close summary access ([#141](https://github.com/johnny4young/puntovivo/issues/141)) ([3bd6160](https://github.com/johnny4young/puntovivo/commit/3bd6160820de916b3d7d4900b70190e2f74074b0))

### Performance

- **inventory:** materialize the per-product stock rollup via database triggers ([#138](https://github.com/johnny4young/puntovivo/issues/138)) ([53b6438](https://github.com/johnny4young/puntovivo/commit/53b643808b3a2a97d78731332d49765bfd1925db))

## [1.3.0](https://github.com/johnny4young/puntovivo/compare/v1.2.2...v1.3.0) (2026-07-07)

### Features

- **inventory:** units/lots/FEFO + margin/COGS reporting core + deep-review hardening & auth rotation ([#132](https://github.com/johnny4young/puntovivo/issues/132)) ([583c9a4](https://github.com/johnny4young/puntovivo/commit/583c9a48e687012a3852a31da36b0afbb10e7c39))

## [1.2.2](https://github.com/johnny4young/puntovivo/compare/v1.2.1...v1.2.2) (2026-06-29)

### Bug Fixes

- **release:** correct web-job cache note and harden the desktop upload step ([#125](https://github.com/johnny4young/puntovivo/issues/125)) ([61dfc50](https://github.com/johnny4young/puntovivo/commit/61dfc50f51a5de929cf98ea8f8fffb973215f4e1))

## [1.2.1](https://github.com/johnny4young/puntovivo/compare/v1.2.0...v1.2.1) (2026-06-29)

### Bug Fixes

- **desktop:** forge cleanup, differential updates, smaller asar, website tests ([#123](https://github.com/johnny4young/puntovivo/issues/123)) ([31292e7](https://github.com/johnny4young/puntovivo/commit/31292e73fba045165b9852e74a90794b4f704197))

## [1.2.0](https://github.com/johnny4young/puntovivo/compare/v1.1.13...v1.2.0) (2026-06-28)

### Features

- **desktop:** auto-update via electron-updater instead of update-electron-app ([61c9474](https://github.com/johnny4young/puntovivo/commit/61c9474c60aa4a4916ee25a088796b5a7c6100db))

## [1.1.13](https://github.com/johnny4young/puntovivo/compare/v1.1.12...v1.1.13) (2026-06-28)

### Bug Fixes

- **desktop:** upload the desktop zip via gh from bash on every runner ([fe1c5f3](https://github.com/johnny4young/puntovivo/commit/fe1c5f3d7076fc10be36a5f641be9e39b8643f7c))

## [1.1.12](https://github.com/johnny4young/puntovivo/compare/v1.1.11...v1.1.12) (2026-06-28)

### Bug Fixes

- **desktop:** make the smoke asar check slash-agnostic on Windows ([98d8e27](https://github.com/johnny4young/puntovivo/commit/98d8e278a3c727425d12c9ca12ae70d8ae1d120b))

## [1.1.11](https://github.com/johnny4young/puntovivo/compare/v1.1.10...v1.1.11) (2026-06-28)

### Bug Fixes

- **desktop:** resolve the smoke repo root with fileURLToPath on Windows ([316d058](https://github.com/johnny4young/puntovivo/commit/316d058488d72b45f81fe6f483ca6cf2765caccb))

## [1.1.10](https://github.com/johnny4young/puntovivo/compare/v1.1.9...v1.1.10) (2026-06-28)

### Bug Fixes

- **desktop:** configure the github publish provider for electron-builder ([03fdf3f](https://github.com/johnny4young/puntovivo/commit/03fdf3f0bf29da7f9816e00cf7fcef34fecce85b))
- **desktop:** pin a flat electron-builder artifactName ([29b3025](https://github.com/johnny4young/puntovivo/commit/29b3025ecb118f3324c4287b73eae6cc12171a07))
- **desktop:** stop electron-builder from auto-publishing on CI ([2de712f](https://github.com/johnny4young/puntovivo/commit/2de712f306ed2e5652886373ff4c9d19a3466685))

## [1.1.9](https://github.com/johnny4young/puntovivo/compare/v1.1.8...v1.1.9) (2026-06-28)

### Bug Fixes

- **desktop:** skip @electron/get's hanging SHASUMS download in CI ([705f265](https://github.com/johnny4young/puntovivo/commit/705f265f3e2c8754c979f3d71d0dfbeb34bb2d08))

## [1.1.8](https://github.com/johnny4young/puntovivo/compare/v1.1.7...v1.1.8) (2026-06-28)

### Bug Fixes

- **desktop:** copy the native closure flat to stop the CI packaging hang ([3d06554](https://github.com/johnny4young/puntovivo/commit/3d065544207c8e1752ba0f5e17f7a3032c6286b3))

## [1.1.7](https://github.com/johnny4young/puntovivo/compare/v1.1.6...v1.1.7) (2026-06-28)

### Bug Fixes

- **desktop:** drop electronZipDir, let @electron/get fetch the packaging electron ([7ac0029](https://github.com/johnny4young/puntovivo/commit/7ac0029e7e6d72c06198d5d45fc16c27bb282eca))

## [1.1.6](https://github.com/johnny4young/puntovivo/compare/v1.1.5...v1.1.6) (2026-06-28)

### Bug Fixes

- **desktop:** package the native modules vite externalizes ([1d3775f](https://github.com/johnny4young/puntovivo/commit/1d3775fb84fc7d17d2958150ce650e9a72a2748a))

## [1.1.5](https://github.com/johnny4young/puntovivo/compare/v1.1.4...v1.1.5) (2026-06-28)

### Bug Fixes

- **desktop:** force exit after make and cap the job runtime ([be93eeb](https://github.com/johnny4young/puntovivo/commit/be93eebb414330efd1377f2bfcf3406b06b90ebd))

## [1.1.4](https://github.com/johnny4young/puntovivo/compare/v1.1.3...v1.1.4) (2026-06-28)

### Bug Fixes

- **desktop:** keep the event loop alive so CI packaging completes ([d1a1bf0](https://github.com/johnny4young/puntovivo/commit/d1a1bf04b15d9990588886119afa6c268e5d86f3))

## [1.1.3](https://github.com/johnny4young/puntovivo/compare/v1.1.2...v1.1.3) (2026-06-28)

### Bug Fixes

- **desktop:** build packaged app in CI via electronZipDir ([57910a0](https://github.com/johnny4young/puntovivo/commit/57910a013e24e5d1d4ee75f4db95b9cc09e642e3))

## [1.1.2](https://github.com/johnny4young/puntovivo/compare/v1.1.1...v1.1.2) (2026-06-28)

### Bug Fixes

- **desktop:** build a portable zip on every platform via MakerZIP ([a50ac14](https://github.com/johnny4young/puntovivo/commit/a50ac14afa3c1c594bfe167972e5efead123e140))

## [1.1.1](https://github.com/johnny4young/puntovivo/compare/v1.1.0...v1.1.1) (2026-06-28)

### Bug Fixes

- **desktop:** load forge config from plain JS so make resolves makers in CI ([1924842](https://github.com/johnny4young/puntovivo/commit/1924842d8b3dbc8969bb4dddb69302d4be7ceca7))

## [1.1.0](https://github.com/johnny4young/puntovivo/compare/v1.0.0...v1.1.0) (2026-06-27)

### Features

- **website:** add marketing site with i18n, theme and Pages deploy ([7b585cc](https://github.com/johnny4young/puntovivo/commit/7b585cca721b54e6d6cae5fdf92bd5a4a554df94))
- **website:** add secondary pages with client-side routing ([67ba973](https://github.com/johnny4young/puntovivo/commit/67ba9734b729fbee8604635380574b5fc4ef55b3))
- **website:** pre-render routes to static HTML for SEO ([ebafe37](https://github.com/johnny4young/puntovivo/commit/ebafe378c369dad9f8bec8b2c59c012cf3b6a35d))
- **website:** rewrite content to reflect real project state ([fff7448](https://github.com/johnny4young/puntovivo/commit/fff74486228038985ffe6d187299937d8f63a66f))

### Bug Fixes

- **website:** add favicon so the browser tab shows the Puntovivo logo ([1002cdc](https://github.com/johnny4young/puntovivo/commit/1002cdc6ae2fe2f7c7e708677d5a56fc5193cce2))
- **website:** resolve nav and footer anchor links 404 under the Pages base ([5af4793](https://github.com/johnny4young/puntovivo/commit/5af47932c16076ee5e455abc7bd4f1f28678d909))

## [2026-04-22]

### Added

- Administrators can now create, edit, duplicate, activate, and set default receipt templates for sales receipts, quotations, and fiscal DEE documents.
- Receipt templates now support configurable sections such as logos, free text, item lists, totals, payment summaries, separators, QR codes, and barcodes.
- The receipt template editor now includes a live preview so layout changes can be reviewed before saving.

### Changed

- Receipt template previews and starter layouts now follow the active application language, keeping English and Spanish output consistent.
- The login and main navigation experience now have broader bilingual coverage in English and Spanish.

---

## [0.13.0] - 2026-04-11

### Added

- Purchase history now shows the latest return activity more clearly.
- Orders now show staged receiving progress and provide faster receiving actions.
- The sync center now gives clearer visibility into retries and failures.

### Changed

- Purchase activity views now make return accountability easier to track.

### Performance

- Export-heavy screens load more efficiently.
- Route loading was optimized to reduce the initial wait when opening the app.

---

## [0.12.0] - 2026-04-09

### Added

- Users can now change their own password from the application menu.
- Sessions now recover more smoothly when temporary access expires.
- Sensitive account actions now have stronger request protection.

### Changed

- Session handling is now more secure and more resilient across normal use.
- Password changes and administrative resets now invalidate older sessions.
- Account access reacts more safely to role or tenant status changes.
- Stronger password requirements now apply to user creation, resets, and self-service password changes.

---

## [0.11.0] - 2026-04-05

### Added

- The sales interface was redesigned for a cleaner and more structured day-to-day workflow.
- Purchases now support returns with stock restoration.
- Sales now support refunds with stock restoration and reporting-safe handling.
- Companies can manage and choose logos from a dedicated logo library.
- Sales and purchases now support void workflows with stock reversal.
- The POS now includes keyboard shortcuts and faster product search.
- The checkout flow now works better on tablet-sized screens.
- Orders now support partial receiving with per-line progress tracking.
- Purchase orders can now be received directly into stock purchases.
- Teams can manage purchase orders from the application.
- The desktop app now shows update status and install controls.
- The desktop experience now includes safer offline database and sync controls.
- The sync center now supports queue processing, pull snapshots, conflict review, and resolution flows.
- Backup and restore flows now include clearer confirmations.
- Company settings now include backup and receipt-print related controls.
- The app now shows offline sync status more clearly.
- Workstation theme preferences are now preserved.
- Shared notifications, loading states, retry states, and keyboard-friendly tables were expanded across the interface.

---

## [0.10.0] - 2026-03-25

### Added

- Sites can now manage their own assigned storage locations.
- Warehouses now support a location catalog tied to product lookup.
- Customers now support commercial activity classification data.
- Customer catalogs now include stronger classification handling.
- Providers can now be assigned to categories more directly.
- Country, department, and city management is now available.

---

## [0.9.0] - 2026-03-15

### Added

- Initial purchase order and purchase management.
- Inventory management with stock views, movements, and initial inventory.
- A cashier-focused sales terminal.
- Role-based access for administrators, managers, cashiers, and viewers.
- Multi-tenant and multi-site support.
- Cross-platform desktop operation with local-first behavior.
- More reliable local data handling for everyday operation.
