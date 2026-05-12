use core::fmt;
use std::ops::Div;
use std::str::FromStr;

use serde::Deserialize;
use subtle_encoding::base64;
use tendermint_rpc::Url;
use tracing::{debug, trace};

use ibc_proto::cosmos::base::v1beta1::{DecCoin, DecProto};
use ibc_relayer_types::core::ics24_host::identifier::ChainId;

use crate::error::Error;

pub async fn query_eip_base_fee(
    rpc_address: &Url,
    gas_price_denom: &str,
    chain_id: &ChainId,
) -> Result<f64, Error> {
    debug!("Querying EIP-1559-like dynamic gas price from {rpc_address}");

    let chain_name = chain_id.name();

    let is_osmosis = chain_name.starts_with("osmosis") || chain_name.starts_with("osmo-test");
    let is_guru = chain_name.starts_with("guru");

    let url = if is_osmosis {
        format!(
            "{}abci_query?path=\"/osmosis.txfees.v1beta1.Query/GetEipBaseFee\"",
            rpc_address
        )
    } else if is_guru {
        format!(
            "{}abci_query?path=\"/guru.feemarket.v1.Query/Params\"",
            rpc_address
        )
    } else {
        format!(
            "{}abci_query?path=\"/feemarket.feemarket.v1.Query/GasPrices\"&denom={}",
            rpc_address, gas_price_denom
        )
    };

    let response = reqwest::get(&url).await.map_err(Error::http_request)?;

    if !response.status().is_success() {
        return Err(Error::http_response(response.status()));
    }

    #[derive(Deserialize)]
    struct EipBaseFeeHTTPResult {
        result: EipBaseFeeResult,
    }

    #[derive(Deserialize)]
    struct EipBaseFeeResult {
        response: EipBaseFeeResponse,
    }

    #[derive(Deserialize)]
    struct EipBaseFeeResponse {
        value: String,
    }

    let result: EipBaseFeeHTTPResult = response.json().await.map_err(Error::http_response_body)?;

    let amount = if is_osmosis {
        extract_dynamic_gas_price_osmosis(result.result.response.value)?
    } else if is_guru {
        extract_dynamic_gas_price_guru(result.result.response.value)?
    } else {
        extract_dynamic_gas_price(result.result.response.value)?
    };

    trace!("EIP-1559 base fee: {amount}");

    Ok(amount)
}

/// This method extracts the gas base fee from Skip's feemarket
fn extract_dynamic_gas_price(encoded: String) -> Result<f64, Error> {
    let decoded = base64::decode(encoded).map_err(Error::base64_decode)?;

    let gas_price_response: GasPriceResponse =
        prost::Message::decode(decoded.as_ref()).map_err(|e| {
            Error::protobuf_decode("feemarket.feemarket.v1.GasPricesResponse".to_string(), e)
        })?;
    let dec_coin = gas_price_response
        .price
        .ok_or_else(Error::empty_response_value)?;
    let base_fee_uint128 = Uint128::from_str(&dec_coin.amount).map_err(Error::parse_int)?;

    let dec = Decimal::new(base_fee_uint128);
    f64::from_str(dec.to_string().as_str()).map_err(Error::parse_float)
}

/// This method extracts the gas base fee from Osmosis EIP-1559
fn extract_dynamic_gas_price_osmosis(encoded: String) -> Result<f64, Error> {
    let decoded = base64::decode(encoded).map_err(Error::base64_decode)?;

    let dec_proto: DecProto = prost::Message::decode(decoded.as_ref())
        .map_err(|e| Error::protobuf_decode("cosmos.base.v1beta1.DecProto".to_string(), e))?;

    let base_fee_uint128 = Uint128::from_str(&dec_proto.dec).map_err(Error::parse_int)?;

    let dec = Decimal::new(base_fee_uint128);
    f64::from_str(dec.to_string().as_str()).map_err(Error::parse_float)
}

/// This method extracts the gas price from Guru's feemarket params query.
fn extract_dynamic_gas_price_guru(encoded: String) -> Result<f64, Error> {
    let decoded = base64::decode(encoded).map_err(Error::base64_decode)?;

    let params_response: GuruQueryParamsResponse = prost::Message::decode(decoded.as_ref())
        .map_err(|e| {
            Error::protobuf_decode("guru.feemarket.v1.QueryParamsResponse".to_string(), e)
        })?;

    let min_gas_price = params_response
        .params
        .ok_or_else(Error::empty_response_value)?
        .min_gas_price;

    let min_gas_price_atomics = String::from_utf8(min_gas_price).map_err(|e| {
        Error::other(format!(
            "failed to decode Guru LegacyDec bytes as UTF-8: {e}"
        ))
    })?;
    let base_fee_uint128 =
        Uint128::from_str(min_gas_price_atomics.as_str()).map_err(Error::parse_int)?;

    let dec = Decimal::new(base_fee_uint128);
    f64::from_str(dec.to_string().as_str()).map_err(Error::parse_float)
}

/// GasPriceResponse is the response type for the Query/GasPrice RPC method.
/// Returns a gas price in specified denom.
#[allow(clippy::derive_partial_eq_without_eq)]
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct GasPriceResponse {
    #[prost(message, optional, tag = "1")]
    pub price: ::core::option::Option<DecCoin>,
}

/// QueryParamsResponse is the response type for Guru's Query/Params RPC method.
/// Returns feemarket params, including `min_gas_price`.
#[allow(clippy::derive_partial_eq_without_eq)]
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct GuruQueryParamsResponse {
    #[prost(message, optional, tag = "1")]
    pub params: ::core::option::Option<GuruFeeMarketParams>,
}

/// Params defines Guru feemarket parameters.
/// `min_gas_price` is serialized as LegacyDec bytes (integer atomics in text form).
#[allow(clippy::derive_partial_eq_without_eq)]
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct GuruFeeMarketParams {
    #[prost(bytes = "vec", tag = "7")]
    pub min_gas_price: ::prost::alloc::vec::Vec<u8>,
}

/// Extracted from `cosmwasm-std`
///
/// <https://docs.rs/cosmwasm-std/latest/src/cosmwasm_std/math/uint128.rs.html>
#[derive(Clone, Copy)]
struct Uint128(u128);

impl Uint128 {
    pub const fn new(value: u128) -> Self {
        Self(value)
    }

    pub fn is_zero(&self) -> bool {
        self.0 == 0
    }

    pub fn checked_rem(&self, rhs: Self) -> Option<Self> {
        self.0.checked_rem(rhs.0).map(Self)
    }
}

impl FromStr for Uint128 {
    type Err = std::num::ParseIntError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        s.parse::<u128>().map(Self)
    }
}

impl Div<Uint128> for Uint128 {
    type Output = Self;

    fn div(self, rhs: Self) -> Self::Output {
        Self(
            self.0
                .checked_div(rhs.0)
                .expect("attempt to divide by zero"),
        )
    }
}

impl fmt::Display for Uint128 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Extracted from `cosmwasm-std`
///
/// <https://docs.rs/cosmwasm-std/latest/src/cosmwasm_std/math/decimal.rs.html>
#[derive(Clone, Copy)]
struct Decimal(Uint128);

impl Decimal {
    const DECIMAL_FRACTIONAL: Uint128 = Uint128::new(1_000_000_000_000_000_000u128); // 1*10**18
    pub const DECIMAL_PLACES: u32 = 18;

    pub const fn new(value: Uint128) -> Self {
        Self(value)
    }
}

impl fmt::Display for Decimal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use core::fmt::Write;

        let whole = (self.0) / Self::DECIMAL_FRACTIONAL;
        let fractional = (self.0).checked_rem(Self::DECIMAL_FRACTIONAL).unwrap();

        if fractional.is_zero() {
            write!(f, "{whole}")
        } else {
            let fractional_string = format!(
                "{:0>padding$}",
                fractional,
                padding = Self::DECIMAL_PLACES as usize
            );
            f.write_str(&whole.to_string())?;
            f.write_char('.')?;
            f.write_str(fractional_string.trim_end_matches('0'))?;
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use prost::Message;

    use super::{extract_dynamic_gas_price_guru, GuruFeeMarketParams, GuruQueryParamsResponse};

    #[test]
    fn extract_dynamic_gas_price_guru_uses_min_gas_price() {
        let response = GuruQueryParamsResponse {
            params: Some(GuruFeeMarketParams {
                min_gas_price: b"25000000000000000".to_vec(),
            }),
        };

        let encoded_response = subtle_encoding::base64::encode(response.encode_to_vec());
        let encoded_response =
            String::from_utf8(encoded_response).expect("base64 must be valid UTF-8");

        let min_gas_price = extract_dynamic_gas_price_guru(encoded_response)
            .expect("query params response should decode");

        assert!(
            (min_gas_price - 0.025).abs() < 0.000000000001,
            "expected 0.025, got {min_gas_price}"
        );
    }

    #[test]
    fn extract_dynamic_gas_price_guru_requires_params() {
        let response = GuruQueryParamsResponse { params: None };
        let encoded_response = subtle_encoding::base64::encode(response.encode_to_vec());
        let encoded_response =
            String::from_utf8(encoded_response).expect("base64 must be valid UTF-8");

        let result = extract_dynamic_gas_price_guru(encoded_response);

        assert!(result.is_err(), "expected error when params are missing");
    }
}
