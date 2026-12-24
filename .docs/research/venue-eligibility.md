# Futures venue eligibility for a Brazilian resident

Research date: 2026-12-24. Scope: Brazilian resident individual, real money later.
This is research, not legal or tax advice. Current stage is public market data only.

## 1. Question and scope

Can a Brazilian resident individual legally and operationally hold and trade
crypto USD-M futures/perpetuals on Binance, or on another venue with a public
API, before this project moves from public-data research and paper trading to
real money? The bot currently records public Binance USD-M futures market data
without an account. This note verifies official venue and Brazilian regulator
sources as of 2026-12-24 and separates verified facts from open legal questions.

## 2. Binance USD-M eligibility for Brazil

### 2.1 Official Binance position (Binance Brazil vs global/ADGM)

Source: Binance FAQ "Binance Brasil: entenda as mudanças nos nossos serviços",
published 2026-10-08, updated 2026-12-23 (accessed 2026-12-24). Direct
`binance.com` fetch was blocked by AWS WAF; the same article ID was verified on
the official `binance.info` mirror.

- **Local entity (Binance Brazil).** By 2026-10-29 all Brazil users are moved to
  an individual payment account at Binance Brasil Corretora de Câmbio e Valores
  Mobiliários S.A. (CNPJ 68.757.681/0001-70); virtual-asset services are
  provided by BBrasil Sociedade Prestadora de Serviços de Ativos Virtuais Ltda.
  (CNPJ 68.627.500/0001-91), under Banco Central do Brasil (BCB) Resolutions
  519, 520 and 521. Custody remains with Nest Clearing and Custody Ltd.
  (FSRA/ADGM).
- **Derivatives restriction.** Binance states, citing Law 6.385/1976 and
  regulator interpretations, that it cannot and does not offer derivatives
  (including futures) to residents of Brazil (FAQ Q13, Q15, Q30, Q32). It also
  states that Binance Brasil never offered derivatives/futures to Brazil
  residents.
- **Local product restrictions.** From 2026-10-27: Loans, Binance Pool, Cloud
  Mining, Margin (no new margin orders), Launchpool, Megadrop, HODLer Airdrops
  and Alpha 2.0 are restricted; 22 tokens are delisted; Agentic subaccount
  futures/margin permissions are disabled (FAQ Q11, Q16, Q22).
- **Separate ADGM international account.** Binance says a user who, on their own
  initiative, wants products outside BCB regulation (Futures/Derivatives) can
  only access them through a *separate international account* offered by the
  Binance ADGM entity (Nest Exchange Limited, FSRA-recognised for derivatives).
  Binance says it does not actively offer these products to Brazilian clients
  and they are not regulated by CVM or BCB; for Brazilian reporting they are
  treated as operations abroad (FAQ Q13, Q15, Q30, Q31, Q33). A Brazil resident
  cannot keep only the international account: the local regulated relationship
  is mandatory if using Binance (FAQ Q14). The only product Binance says is
  enabled in the international account at that time is crypto derivatives/futures
  (FAQ Q13).
- **KYC/account requirements.** Existing KYC is migrated to the Brazilian entity;
  re-KYC is not required unless data is outdated (FAQ Q6). A BCB Resolution
  520/2025 risk-profile questionnaire (4 questions, 30 days) is required to keep
  trading after the deadline (FAQ Q21). Opening the separate ADGM account
  requires accepting ADGM terms and may require additional information from the
  Abu Dhabi entity (FAQ Q13, Q30). Brazilian residents abroad with valid foreign
  proof of address are not migrated (FAQ Q7).
- **Tax/reporting statements (exchange-stated, not tax advice).** Binance FAQ
  Q23-Q29 states: from 2026-10-29 local operations are taxed as Brazilian
  investments, with a R$35k monthly sale exemption and progressive 15%-22.5%
  capital-gains rates; products kept abroad follow Law 14.754/2023 (flat 15%
  annually, no R$35k exemption); the local entity reports to Receita Federal;
  international Binance reports monthly transaction-level data (and CARF from
  2027 to UAE authorities), while the user remains responsible for reporting
  foreign operations. Official RFB sources confirm monthly DeCripto reporting
  for individuals operating on foreign exchanges or outside an exchange (IN RFB
  2291/2025; deadline last business day of the following month) and the R$35k
  monthly exemption / progressive rates for crypto disposals (RFB 2023 note,
  pre-2026 context).

### 2.2 Brazilian regulator sources

- **BCB.** Resolutions BCB 519, 520 and 521 (2025-11-10) created the SPSAV
  regime, rules for authorisation, virtual-asset services, and FX/international
  capital treatment; Resolution 520 entered into force 2026-02-02. Binance and
  Bybit describe a transition/authorisation deadline of 2026-10-29. This regime
  covers virtual-asset intermediation/custody, not CVM-regulated securities
  derivatives.
- **CVM.** CVM Parecer de Orientação 40 (2022-10-11) sets the functional approach
  to crypto assets that are securities. In PAS 19957.008369/2022-11 against
  B Fintech (Binance Futures), CVM treated crypto derivatives as securities under
  art. 2 of Law 6.385/1976 and pursued unregistered public offering to Brazilian
  residents; CVM had issued Ato Declaratório 17.961 in 2020. On 2024-08-13 CVM
  accepted a R$9.6 million settlement with B Fintech; the decision notes the
  Binance group acquired a CCVM/DTVM to be able to offer derivatives in Brazil
  in the future after BCB/CVM approval. No approval to offer derivatives to
  Brazilian residents was verified as of 2026-12-24.

### 2.3 Unknown / conflicting points

- Binance's FAQ allows a self-initiated ADGM international account for
  derivatives while also saying Binance does not offer derivatives to Brazil
  residents. Whether an individual Brazilian retail client may lawfully use that
  account, and whether CVM's public-offering rules reach it, is a legal question
  not resolved by the FAQ. Treat as **uncertain, requires Brazilian counsel**.
- The BCB/CVM perimeter between "virtual-asset services" and "securities
  derivatives" is split between two regulators; no single official page gives a
  retail-investor eligibility answer.

## 3. Alternatives checked (official sources)

| Venue | Brazil eligibility (verified) | Custody / KYC | API, data, fees | Caveat |
|---|---|---|---|---|
| **Bybit** | Global restricted-countries page (updated 2026-10-16) does **not** list Brazil as an excluded jurisdiction, but official Bybit announcements state Brazil is a jurisdiction where **Derivatives trading is restricted** (e.g. 2026-08-31 Grid Trading announcement) and Brazil users were migrated to a local Brazilian entity from 2026-09-24 (2026-07-20 announcement: "access to products that are not permitted locally will be restricted"). | Centralised; local entity Bybit Brasil SPSAV Ltda. (CNPJ 66.739.170/0001-09) is a BCB-520 virtual-asset broker for intermediation and custody (2026-10-19 announcement; Brazil platform terms effective 2026-09-24). KYC/KYB, CPF/CNPJ, risk profile required. | Global V5 API covers spot/derivatives and public market data; futures VIP0 fee on global page is maker 0.02% / taker 0.055%. Local-entity API/derivative permissions not verified; derivatives restricted anyway. | Derivatives/perps **not eligible** for Brazil retail per official announcements. Local entity services are spot/custody in BRL. |
| **OKX** | Risk & Compliance Disclosure (updated 2026-11-14) says Brazil is specifically restricted for **derivatives-related and P2P services**. 2024-02-05 Brazil announcement told users to close perpetuals/futures/options before migration to the local entity. Spot margin for the Brazil entity ended by 2026-10-30 (2026-10-14 announcement). | Centralised; local entity for Brazil residents (global ToS updated 2026-12-16 lists OKX Brazil; a 2024 announcement names OKX Sociedade Prestadora de Serviços de Ativos Virtuais Ltda./OKX Serviços Digitais Ltda.). KYC required. | Global OKX API/public data exists, but Brazil entities are not offered derivatives. Perpetual Futures User Agreement (updated 2026-10-28) itself warns it may not apply to all customers. | Derivatives **not eligible** for Brazil local users. Conflict: global ToS also lists OKX El Salvador for post-2026-02-19 registrants in a list including Brazil, while the El Salvador local terms describe El Salvador residents; unresolved drafting ambiguity. Do not infer eligibility from global/localized help pages. |
| **Hyperliquid** | Terms of Use (fetched 2026-12-24; page text carries no reliable last-updated date) define Restricted Persons as US, Ontario, sanctioned/export-control territories and their citizens; **Brazil is not listed**. Terms say neither Interface nor Hyperliquid is licensed/approved/registered by any government authority. | Non-custodial: user connects a non-custodial wallet; Hyperliquid Corp has no custody/control (Terms 1.4; official FAQ confirms self-custody). Interface terms describe no account/KYC onboarding for trading; only wallet signatures. No BRL fiat ramp. | Public REST API `https://api.hyperliquid.xyz/info` (market data/candles/L2 etc.) and signed exchange API; rate limit 1200 weight/min per IP, websocket limits (10 connections, 1000 subscriptions). Perps base fee tier 0: taker 0.045%, maker 0.015%; interface itself charges no fee (Terms 6.3), protocol fees apply. | Technically reachable and not blocked in Terms, but unlicensed/unregulated, self-custody key risk, no Brazilian entity or investor protection, legal treatment of offshore perps for a Brazilian individual **not verified / requires counsel**. Terms require user to comply with local law. |
| **B3 (domestic regulated fallback, not a perp)** | B3 lists Bitcoin futures (BIT) in BRL: 0.01 BTC contract, financial settlement, monthly expiry (last Friday), retail access via brokerage; trading 08:00-18:30 from 2026-03-09 and 08:00-20:00 from 2026-04-20 (2026-01-08 B3 news). | Exchange/clearinghouse model; no crypto custody; access through a CVM-regulated brokerage. | B3 publishes derivatives bulletins (BVBG.086/187); public real-time/API access was **not verified**. Not 24/7 and not perpetual. | Different product profile (monthly BRL futures, business hours). Worth evaluating as a compliant domestic route; verify brokerage, margin and data licensing. |

**Bottom line on alternatives:** Bybit and OKX derivatives are restricted for
Brazil residents. Hyperliquid is the only researched perp venue not listing
Brazil as restricted, but it is unlicensed/non-custodial with unresolved
Brazilian legal/tax questions. B3 futures are a regulated domestic alternative
with a different product shape.

## 4. Practical implications for this project

- **Remain paper/public-data only for now.** Recording public Binance USD-M
  futures data without an account does not create trading eligibility or KYC
  obligations. Do not add API keys, account credentials, signing code or real
  orders yet. Public data from Bybit/OKX/Hyperliquid can be evaluated for
  research if their API terms allow it, but this task changes no code and
  downloads no market data.
- **No verified real-money retail path via Binance Brazil, Bybit Brazil or OKX
  Brazil for crypto derivatives.** Binance's only derivatives route is a
  self-initiated, separate ADGM international account (not actively offered, not
  CVM/BCB regulated, foreign-operations reporting). Hyperliquid is unlicensed
  self-custody. Both need Brazilian legal and tax review before funding.
- **Account/entity documents needed before any real money:** CPF, identity and
  proof of address (KYC), suitability/risk profile; tax residency/foreign
  operations declarations; source-of-funds evidence; for an international/ADGM
  account, ADGM entity onboarding and terms; if using a company, CNPJ, KYB,
  beneficial-ownership documents; written venue confirmation that a Brazilian
  resident account and derivatives access are permitted; written Brazilian
  counsel opinion on CVM/BCB perimeter and cross-border offering; tax advisor
  sign-off on DeCripto reporting and capital-gains treatment.
- **Concrete next verification steps:**
  1. Request written confirmation from Binance support that a Brazilian resident
     may open/use the ADGM international account for USD-M futures, including
     API access and any restrictions; save the reply.
  2. Ask Bybit and OKX support (Brazil entity) in writing whether any crypto
     perp/futures product is enabled for a Brazilian CPF account; retain replies.
  3. Test (without funds/account) whether Hyperliquid's frontend/API is reachable
     from Brazil and confirm its geoblocking/terms with the operator; obtain a
     Brazilian counsel memo on individual use and tax reporting.
  4. Contact a Brazilian brokerage/B3 about retail BIT futures access, margin,
     fees and market-data/API availability.
  5. Have Brazilian counsel and an accountant review the chosen route before any
     real-money or live-key work; re-check regulator and venue pages before
     funding.

## 5. Sources (all accessed 2026-12-24)

**Binance**
- Binance FAQ "Binance Brasil: entenda as mudanças nos nossos serviços"
  (published 2026-10-08; updated 2026-12-23):
  https://www.binance.com/pt-BR/support/faq/detail/d79576b30c8240118a043129e0c21398
  (same article verified at https://www.binance.info/pt-BR/support/faq/detail/d79576b30c8240118a043129e0c21398)

**Brazil regulators / tax**
- BCB note "Banco Central regulamenta o uso de ativos virtuais..." (2025-11-10):
  https://www.bcb.gov.br/detalhenoticia/20918/nota
- BCB Resolution 519 (2025-11-10):
  https://www.bcb.gov.br/estabilidadefinanceira/exibenormativo?tipo=Resolu%C3%A7%C3%A3o%20BCB&numero=519
- BCB Resolution 520 (2025-11-10):
  https://www.bcb.gov.br/estabilidadefinanceira/exibenormativo?tipo=Resolu%C3%A7%C3%A3o%20BCB&numero=520
- BCB Resolution 521 (2025-11-10):
  https://www.bcb.gov.br/estabilidadefinanceira/exibenormativo?tipo=Resolu%C3%A7%C3%A3o%20BCB&numero=521
- CVM Parecer de Orientação 40 (2022-10-11):
  https://www.gov.br/cvm/pt-br/assuntos/noticias/2022/cvm-divulga-parecer-de-orientacao-sobre-criptoativos-e-o-mercado-de-valores-mobiliarios
- CVM decision PAS 19957.008369/2022-11 (2024-08-13):
  https://conteudo.cvm.gov.br/decisoes/2024/20240813_R1/20240813_D2919.html
  and https://conteudo.cvm.gov.br/export/sites/cvm/decisoes/anexos/2024/20240813/2919_23.pdf
- Receita Federal "Declarar operações com criptoativos" (page modified
  2026-12-21): https://www.gov.br/pt-br/servicos/declarar-operacoes-com-criptoativos
- Receita Federal DeCripto / IN RFB 2291/2025:
  https://www.gov.br/receitafederal/pt-br/assuntos/orientacao-tributaria/declaracoes-e-demonstrativos/criptoativos/decripto
- Receita Federal 2023 note on crypto declarations and R$35k exemption:
  https://www.gov.br/fazenda/pt-br/assuntos/noticias/2023/marco/receita-federal-esclarece-sobre-declaracao-de-operacoes-com-moedas-virtuais

**Bybit**
- Service Restricted Countries (updated 2026-10-16):
  https://www.bybit.com/en/help-center/article/Service-Restricted-Countries
- "Important update for Bybit users in Brazil" (2026-07-20):
  https://announcements.bybit.com/en/article/important-update-for-bybit-users-in-brazil--art1501e51cfacf/
- "Prestadora de Serviços de Ativos Virtuais" (2026-10-19):
  https://announcements.bybit.com/pt-PT/article/prestadora-de-servicos-de-ativos-virtuais--arte3aafca086f9/
- Bybit Brasil Platform Terms and Conditions (effective 2026-09-24):
  https://www.bybit.com/pt-BR/legal/terms-of-service/BybitSPSAV-Platform-Terms-and-Conditions
- Grid Trading announcement noting Brazil derivatives restriction (2026-08-31):
  https://announcements.bybit.com/en/article/grid-trading-earn-on-every-wave--artbb6086cb8dd6/
- Bybit V5 API docs (accessed 2026-12-24):
  https://bybit-exchange.github.io/docs/v5/intro
- Bybit futures fees (accessed 2026-12-24): https://www.bybit.com/en/fee/futures

**OKX**
- Risk & Compliance Disclosure (updated 2026-11-14):
  https://www.okx.com/en-br/help/risk-compliance-disclosure
- Terms of Service (updated 2026-12-16):
  https://www.okx.com/en-br/help/terms-of-service
- OKX El Salvador Terms (updated 2026-11-04):
  https://www.okx.com/en-br/help/terms-of-service-el-salvador
- "OKX Brazil is updating its terms of service" (2024-02-05):
  https://www.okx.com/en-br/help/a-okx-brasil-esta-atualizando-seus-termos-de-servicos
- "OKX Brazil Announces the End Of Spot Margin Trading" (2026-10-14):
  https://www.okx.com/en-br/help/okx-brasil-anuncia-fim-do-margin-trading-a-vista
- Perpetual Futures Trading User Agreement (updated 2026-10-28):
  https://www.okx.com/en-br/help/okx-perpetual-swap-trading-user-agreement

**Hyperliquid**
- Terms of Use (accessed 2026-12-24): https://app.hyperliquid.xyz/terms
- Non-custodial FAQ (accessed 2026-12-24):
  https://hyperliquid.gitbook.io/hyperliquid-docs/support/faq/i-got-scammed-hacked
- API docs (accessed 2026-12-24):
  https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api
- Info endpoint docs (accessed 2026-12-24):
  https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/info-endpoint
- Rate limits (accessed 2026-12-24):
  https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/rate-limits-and-user-limits
- Fees (accessed 2026-12-24):
  https://hyperliquid.gitbook.io/hyperliquid-docs/trading/fees

**B3**
- Futuro de Bitcoin em Reais (accessed 2026-12-24):
  https://www.b3.com.br/pt_br/produtos-e-servicos/negociacao/criptoativos/futuro-de-bitcoin-em-reais.htm
- B3 news on extended crypto-futures trading hours (2026-01-08):
  https://www.b3.com.br/pt_br/noticias/b3-ampliara-horario-de-negociacao-para-futuros-de-criptomoedas-e-de-ouro-a-partir-de-marco.htm
