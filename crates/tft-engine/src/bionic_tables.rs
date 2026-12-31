//! The tables of Intel's maths library as Android's x86-64 libm carries them (bionic, libm/x86_64: s_sin.S, e_atan2.S, e_acos.S;
//! Copyright (c) 2014 Intel Corporation, BSD licence), and the estimate of 1 / x of an AMD Zen 3; bionic.rs uses them. Each
//! number is a double's bits.
//!
//! Copyright (c) 2014, Intel Corporation
//! All rights reserved.
//!
//! Redistribution and use in source and binary forms, with or without modification, are permitted provided that the following
//! conditions are met:
//!
//! * Redistributions of source code must retain the above copyright notice, this list of conditions and the following disclaimer.
//! * Redistributions in binary form must reproduce the above copyright notice, this list of conditions and the following disclaimer
//!   in the documentation and/or other materials provided with the distribution.
//! * Neither the name of Intel Corporation nor the names of its contributors may be used to endorse or promote products derived
//!   from this software without specific prior written permission.
//!
//! THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT
//! NOT LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL
//! THE COPYRIGHT OWNER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES
//! (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS
//! INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE
//! OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.

/// For each 1/64 turn: the cosine less a power of two, the sine, the sine's tail, that power of two
#[rustfmt::skip]
pub static TURNS: [[u64; 4]; 64] = [
    [0x0, 0x0, 0x0, 0x3ff0000000000000],
    [0xbf73b92e176d6d31, 0x3fb917a6bc29b42c, 0xbc3e2718e0000000, 0x3ff0000000000000],
    [0xbf93ad06011469fb, 0x3fc8f8b83c69a60b, 0xbc626d19c0000000, 0x3ff0000000000000],
    [0xbfa60bea939d225a, 0x3fd294062ed59f06, 0xbc75d28da0000000, 0x3ff0000000000000],
    [0xbfb37ca1866b95cf, 0x3fd87de2a6aea963, 0xbc672cede0000000, 0x3ff0000000000000],
    [0xbfbe3a6873fa1279, 0x3fde2b5d3806f63b, 0x3c5e0d8920000000, 0x3ff0000000000000],
    [0xbfc592675bc57974, 0x3fe1c73b39ae68c8, 0x3c8b25dd20000000, 0x3ff0000000000000],
    [0xbfcd0dfe53aba2fd, 0x3fe44cf325091dd6, 0x3c68076a20000000, 0x3ff0000000000000],
    [0x3fca827999fcef32, 0x3fe6a09e667f3bcd, 0xbc8bdd3420000000, 0x3fe0000000000000],
    [0x3fc133cc94247758, 0x3fe8bc806b151741, 0xbc82c5e120000000, 0x3fe0000000000000],
    [0x3fac73b39ae68c87, 0x3fea9b66290ea1a3, 0x3c39f630e0000000, 0x3fe0000000000000],
    [0xbf9d4a2c7f909c4e, 0x3fec38b2f180bdb1, 0xbc76e0b180000000, 0x3fe0000000000000],
    [0xbfbe087565455a75, 0x3fed906bcf328d46, 0x3c7457e620000000, 0x3fe0000000000000],
    [0x3fa4a03176acf82d, 0x3fee9f4156c62dda, 0x3c8760b1e0000000, 0x3fd0000000000000],
    [0xbfac1d1f0e5967d5, 0x3fef6297cff75cb0, 0x3c75621720000000, 0x3fd0000000000000],
    [0xbf9ba1650f592f50, 0x3fefd88da3d12526, 0xbc887df640000000, 0x3fc0000000000000],
    [0x0, 0x3ff0000000000000, 0x0, 0x0],
    [0x3f9ba1650f592f50, 0x3fefd88da3d12526, 0xbc887df640000000, 0xbfc0000000000000],
    [0x3fac1d1f0e5967d5, 0x3fef6297cff75cb0, 0x3c75621720000000, 0xbfd0000000000000],
    [0xbfa4a03176acf82d, 0x3fee9f4156c62dda, 0x3c8760b1e0000000, 0xbfd0000000000000],
    [0x3fbe087565455a75, 0x3fed906bcf328d46, 0x3c7457e620000000, 0xbfe0000000000000],
    [0x3f9d4a2c7f909c4e, 0x3fec38b2f180bdb1, 0xbc76e0b180000000, 0xbfe0000000000000],
    [0xbfac73b39ae68c87, 0x3fea9b66290ea1a3, 0x3c39f630e0000000, 0xbfe0000000000000],
    [0xbfc133cc94247758, 0x3fe8bc806b151741, 0xbc82c5e120000000, 0xbfe0000000000000],
    [0xbfca827999fcef32, 0x3fe6a09e667f3bcd, 0xbc8bdd3420000000, 0xbfe0000000000000],
    [0x3fcd0dfe53aba2fd, 0x3fe44cf325091dd6, 0x3c68076a20000000, 0xbff0000000000000],
    [0x3fc592675bc57974, 0x3fe1c73b39ae68c8, 0x3c8b25dd20000000, 0xbff0000000000000],
    [0x3fbe3a6873fa1279, 0x3fde2b5d3806f63b, 0x3c5e0d8920000000, 0xbff0000000000000],
    [0x3fb37ca1866b95cf, 0x3fd87de2a6aea963, 0xbc672cede0000000, 0xbff0000000000000],
    [0x3fa60bea939d225a, 0x3fd294062ed59f06, 0xbc75d28da0000000, 0xbff0000000000000],
    [0x3f93ad06011469fb, 0x3fc8f8b83c69a60b, 0xbc626d19c0000000, 0xbff0000000000000],
    [0x3f73b92e176d6d31, 0x3fb917a6bc29b42c, 0xbc3e2718e0000000, 0xbff0000000000000],
    [0x0, 0x0, 0x0, 0xbff0000000000000],
    [0x3f73b92e176d6d31, 0xbfb917a6bc29b42c, 0x3c3e2718e0000000, 0xbff0000000000000],
    [0x3f93ad06011469fb, 0xbfc8f8b83c69a60b, 0x3c626d19c0000000, 0xbff0000000000000],
    [0x3fa60bea939d225a, 0xbfd294062ed59f06, 0x3c75d28da0000000, 0xbff0000000000000],
    [0x3fb37ca1866b95cf, 0xbfd87de2a6aea963, 0x3c672cede0000000, 0xbff0000000000000],
    [0x3fbe3a6873fa1279, 0xbfde2b5d3806f63b, 0xbc5e0d8920000000, 0xbff0000000000000],
    [0x3fc592675bc57974, 0xbfe1c73b39ae68c8, 0xbc8b25dd20000000, 0xbff0000000000000],
    [0x3fcd0dfe53aba2fd, 0xbfe44cf325091dd6, 0xbc68076a20000000, 0xbff0000000000000],
    [0xbfca827999fcef32, 0xbfe6a09e667f3bcd, 0x3c8bdd3420000000, 0xbfe0000000000000],
    [0xbfc133cc94247758, 0xbfe8bc806b151741, 0x3c82c5e120000000, 0xbfe0000000000000],
    [0xbfac73b39ae68c87, 0xbfea9b66290ea1a3, 0xbc39f630e0000000, 0xbfe0000000000000],
    [0x3f9d4a2c7f909c4e, 0xbfec38b2f180bdb1, 0x3c76e0b180000000, 0xbfe0000000000000],
    [0x3fbe087565455a75, 0xbfed906bcf328d46, 0xbc7457e620000000, 0xbfe0000000000000],
    [0xbfa4a03176acf82d, 0xbfee9f4156c62dda, 0xbc8760b1e0000000, 0xbfd0000000000000],
    [0x3fac1d1f0e5967d5, 0xbfef6297cff75cb0, 0xbc75621720000000, 0xbfd0000000000000],
    [0x3f9ba1650f592f50, 0xbfefd88da3d12526, 0x3c887df640000000, 0xbfc0000000000000],
    [0x0, 0xbff0000000000000, 0x0, 0x0],
    [0xbf9ba1650f592f50, 0xbfefd88da3d12526, 0x3c887df640000000, 0x3fc0000000000000],
    [0xbfac1d1f0e5967d5, 0xbfef6297cff75cb0, 0xbc75621720000000, 0x3fd0000000000000],
    [0x3fa4a03176acf82d, 0xbfee9f4156c62dda, 0xbc8760b1e0000000, 0x3fd0000000000000],
    [0xbfbe087565455a75, 0xbfed906bcf328d46, 0xbc7457e620000000, 0x3fe0000000000000],
    [0xbf9d4a2c7f909c4e, 0xbfec38b2f180bdb1, 0x3c76e0b180000000, 0x3fe0000000000000],
    [0x3fac73b39ae68c87, 0xbfea9b66290ea1a3, 0xbc39f630e0000000, 0x3fe0000000000000],
    [0x3fc133cc94247758, 0xbfe8bc806b151741, 0x3c82c5e120000000, 0x3fe0000000000000],
    [0x3fca827999fcef32, 0xbfe6a09e667f3bcd, 0x3c8bdd3420000000, 0x3fe0000000000000],
    [0xbfcd0dfe53aba2fd, 0xbfe44cf325091dd6, 0xbc68076a20000000, 0x3ff0000000000000],
    [0xbfc592675bc57974, 0xbfe1c73b39ae68c8, 0xbc8b25dd20000000, 0x3ff0000000000000],
    [0xbfbe3a6873fa1279, 0xbfde2b5d3806f63b, 0xbc5e0d8920000000, 0x3ff0000000000000],
    [0xbfb37ca1866b95cf, 0xbfd87de2a6aea963, 0x3c672cede0000000, 0x3ff0000000000000],
    [0xbfa60bea939d225a, 0xbfd294062ed59f06, 0x3c75d28da0000000, 0x3ff0000000000000],
    [0xbf93ad06011469fb, 0xbfc8f8b83c69a60b, 0x3c626d19c0000000, 0x3ff0000000000000],
    [0xbf73b92e176d6d31, 0xbfb917a6bc29b42c, 0x3c3e2718e0000000, 0x3ff0000000000000],
];

/// The arc tangent of each step of the ratio (from 0.0293 on, 1/16 of a binade apart; the last: a quarter turn), with its tail
#[rustfmt::skip]
pub static TANGENTS: [[u64; 2]; 164] = [
    [0x3f9dfdcdca1cbe00, 0x3cbbf1af541beeeb], [0x3f9efd93b1fa8f00, 0x3caec28b7c82240f],
    [0x3f9ffd55bba97600, 0x3ca2542779d776de], [0x3fa0fe66da9b9480, 0x3ccb774d8c4158a7],
    [0x3fa1fe1a5c2ec480, 0x3ca76218247a3f13], [0x3fa2fdc4e3737d80, 0x3cc72e1a1bc72f46],
    [0x3fa3fd65f169c980, 0x3cc645c8c29c5918], [0x3fa4fcfd072dff00, 0x3cce56d85bec38d0],
    [0x3fa5fc89a5fa3b00, 0x3cb6a576e77e9cff], [0x3fa6fc0b4f27d580, 0x3cbd84466ac1fa70],
    [0x3fa7fb818430da00, 0x3cb4fcf220e10d62], [0x3fa8faebc6b17a80, 0x3cbd35be8e7991af],
    [0x3fa9fa4998698480, 0x3cc7d322907af0ac], [0x3faaf99a7b3dd400, 0x3cb7b4eadff556f1],
    [0x3fabf8ddf139c400, 0x3cc0e7601cb4d580], [0x3facf8137c90a100, 0x3ccdde0567596f06],
    [0x3fadf73a9f9f1880, 0x3c6f6d7251df7a1a], [0x3faef652dceca480, 0x3cc6fac53ba41c56],
    [0x3faff55bb72cfd80, 0x3cca71b6593c96e0], [0x3fb0f99ea71d5280, 0x3cc37b7e58044f28],
    [0x3fb1f86dbf082d40, 0x3cb8ded447119a21], [0x3fb2f719318a4a80, 0x3cba027fa2ef3730],
    [0x3fb3f59f0e7c5580, 0x3cbd6b1338a177e1], [0x3fb4f3fd677292c0, 0x3ccd9008d3626498],
    [0x3fb5f2324fd2d780, 0x3cc93151b4880263], [0x3fb6f03bdcea4b00, 0x3ca9d81fe35da0bd],
    [0x3fb7ee182602f100, 0x3cad1824d59f9e13], [0x3fb8ebc54478fb00, 0x3cc41732880cad25],
    [0x3fb9e94153cfdcc0, 0x3cc8b4665c3ad389], [0x3fbae68a71c72280, 0x3ccc1c014e6910ba],
    [0x3fbbe39ebe6f07c0, 0x3c8bef71e5340b31], [0x3fbce07c5c3cca00, 0x3cc91138e6425919],
    [0x3fbddd21701eba40, 0x3cc7329dff9aedfc], [0x3fbed98c21900400, 0x3ccd7b1699e9b4e1],
    [0x3fbfd5ba9aac2f40, 0x3cc6e32c897989f4], [0x3fc0e6adccf40880, 0x3c88a39739119cbd],
    [0x3fc1e1fafb043720, 0x3cab92de9bac94c2], [0x3fc2dcbdb2fba1e0, 0x3ccf31e50e0aac2a],
    [0x3fc3d6eee8c66260, 0x3cb8b0d1d8674941], [0x3fc4d087a9da4f00, 0x3cc747cc8fc6b7c6],
    [0x3fc5c9811e3ec260, 0x3cb3bead534ffbc3], [0x3fc6c1d4898933c0, 0x3cc8dad56b13f878],
    [0x3fc7b97b4bce5b00, 0x3c91347b0b4f881d], [0x3fc8b06ee2879c20, 0x3cb17739967e7b9e],
    [0x3fc9a6a8e96c8620, 0x3ca873d8079ed0d2], [0x3fca9c231b403260, 0x3cc943a2efa2732a],
    [0x3fcb90d7529260a0, 0x3c9022f621a5c1cb], [0x3fcc84bf8a742e60, 0x3cbb9a908be5f457],
    [0x3fcd77d5df205720, 0x3cc671923454d166], [0x3fce6a148e96ec40, 0x3cbac33591014fbb],
    [0x3fcf5b75f92c80c0, 0x3ccd62adb8f3debf], [0x3fd09dc597d86360, 0x3ca2c5c8e721970d],
    [0x3fd18bf5a30bf170, 0x3cc04c3291d22c70], [0x3fd278372057ef40, 0x3cb6f88322c92038],
    [0x3fd362773707ebc0, 0x3cc79a716aed2634], [0x3fd44aa436c2af00, 0x3cc35150de1d5262],
    [0x3fd530ad9951cd40, 0x3cc3b6a66dfddefe], [0x3fd614840309cfe0, 0x3c99636a3aa3b840],
    [0x3fd6f61941e4def0, 0x3c81ce2a8c848b74], [0x3fd7d5604b63b3f0, 0x3cbd69c885c2b24a],
    [0x3fd8b24d394a1b20, 0x3cb5b6d0ba3748fb], [0x3fd98cd5454d6b10, 0x3cc0cf364c47e854],
    [0x3fda64eec3cc23f0, 0x3cc96d909f257a40], [0x3fdb3a911da65c60, 0x3cc8d70c3d8e5282],
    [0x3fdc0db4c94ec9e0, 0x3ccf19f18c7b659e], [0x3fdcde53432c1350, 0x3c82e982ddf3872a],
    [0x3fddac670561bb40, 0x3cced15bf9117b2f], [0x3fdf40dd0b541410, 0x3cbf2e33691e3eaf],
    [0x3fe0657e94db30c8, 0x3ccf1525b504e5b1], [0x3fe1255d9bfbd2a8, 0x3c9ed42511e3f11d],
    [0x3fe1e00babdefeb0, 0x3cbf9b5c835e1666], [0x3fe2958e59308e30, 0x3c9bd86313ce4fde],
    [0x3fe345f01cce37b8, 0x3cba204226f8e220], [0x3fe3f13fb89e96f0, 0x3cc0f67c5a493228],
    [0x3fe4978fa3269ee0, 0x3ca2483350fe548b], [0x3fe538f57b890618, 0x3ccae448b5425adf],
    [0x3fe5d58987169b18, 0x3c60028e4bc5e7ca], [0x3fe66d663923e080, 0x3ccb48ac80a0ba22],
    [0x3fe700a7c5784630, 0x3cbe73cb2da55211], [0x3fe78f6bbd5d3158, 0x3cc9406a08980374],
    [0x3fe819d0b7158a48, 0x3cc32044eeb16238], [0x3fe89ff5ff57f1f0, 0x3cceaa465a1e885e],
    [0x3fe921fb54442d18, 0x3c81a62633145c07], [0x3fea1a25f2c82500, 0x3cc79d2cf27bb9f4],
    [0x3feb034f38649c80, 0x3cce4177296c907d], [0x3febde70ed439fe0, 0x3ccb2ea54e469fd0],
    [0x3fecac7c57846f98, 0x3cc90dae13ad18a7], [0x3fed6e57cf4f0ac8, 0x3caa2711aea54664],
    [0x3fee24dd44c855d0, 0x3ca7deb184aaccf6], [0x3feed0d97c9041c8, 0x3c9ed9d61c4a25b7],
    [0x3fef730bd281f698, 0x3cb9007887af0cbc], [0x3ff006132e34d614, 0x3ccb6687bf50d1b2],
    [0x3ff04e67277a01d4, 0x3cc85c45525b04fb], [0x3ff092ce471853cc, 0x3c8269f9b3e200c2],
    [0x3ff0d38f2c5ba09c, 0x3cc485e47b9c8052], [0x3ff110eb007f39f4, 0x3cc5da9a00f43560],
    [0x3ff14b1dd5f90ce0, 0x3cadbda551eb380c], [0x3ff1825f074030d8, 0x3caf356e07a87962],
    [0x3ff1b6e192ebbe44, 0x3c9b1b466a88828e], [0x3ff21862f3fade34, 0x3cc2910ec51ad0e9],
    [0x3ff270ef55a53a24, 0x3ca2cca728503d82], [0x3ff2c1a241d66dc0, 0x3ccb0565ab16d51d],
    [0x3ff30b6d796a4da8, 0x3c96254cb03bb199], [0x3ff34f1fbb19eb08, 0x3cb301af3699ec3b],
    [0x3ff38d6a6ce13350, 0x3cc6ed3881757f0a], [0x3ff3c6e650b38044, 0x3ccad6c766b1ce8e],
    [0x3ff3fc176b7a855c, 0x3ccfebbe5c42c0ef], [0x3ff42d70411f9ec0, 0x3cb25611b6fe2113],
    [0x3ff45b54837351a0, 0x3c79e4a72eedacc4], [0x3ff4861b4cfbe70c, 0x3ccfaa60b0b69b35],
    [0x3ff4ae10fc6589a4, 0x3ca627e0baec0556], [0x3ff4d378c1999a0c, 0x3cae37a859c6abe3],
    [0x3ff4f68dea672614, 0x3ccb269f3e560042], [0x3ff51784fa1544b8, 0x3cbb72470dea0ffa],
    [0x3ff5368c951e9cfc, 0x3ca3485c35bab308], [0x3ff56f6f33a3e6a4, 0x3cc710489148709e],
    [0x3ff5a25052114e60, 0x3c78c2d0c89de218], [0x3ff5d013c41adabc, 0x3cb7e0aee8653757],
    [0x3ff5f97315254854, 0x3cc6ceeae5bc4ae4], [0x3ff61f06c6a92b88, 0x3caade0abd0c5397],
    [0x3ff6414d44094c78, 0x3ccc7413eb34718d], [0x3ff660b02c736a04, 0x3cbe5349504ccd5f],
    [0x3ff67d8863bc99bc, 0x3ca3242168f0b9b2], [0x3ff698213a9d5050, 0x3cc48cf8def5cec4],
    [0x3ff6b0bae830c06c, 0x3ccd05ca8fa0091f], [0x3ff6c78c7edeb194, 0x3cb648e6b5883ff8],
    [0x3ff6dcc57bb565fc, 0x3ca6b1bcddc36b8d], [0x3ff6f08f07435fe8, 0x3cce6a858e8f20ff],
    [0x3ff7030cf9403194, 0x3cc71a0f3b4eef50], [0x3ff7145eac2088a0, 0x3ccc04b50d099abf],
    [0x3ff7249faa996a20, 0x3cb6a33079d2031a], [0x3ff7424de90454d0, 0x3ccd8b145cfa3cb4],
    [0x3ff75cbad2a40bd4, 0x3cb482f22bcd7135], [0x3ff77467e364f600, 0x3ca2012dd8656424],
    [0x3ff789bd2c160050, 0x3ccc1755f866a5b5], [0x3ff79d0f3fad1c90, 0x3cc138727dc4fb7d],
    [0x3ff7aea38c1acbd0, 0x3cb6207522b9b7a4], [0x3ff7beb396c56998, 0x3cbd846d2c703b93],
    [0x3ff7cd6f6dc59db4, 0x3c969c1fed612cfc], [0x3ff7daff85a63058, 0x3c91ee9bcca84eb2],
    [0x3ff7e7862aa01578, 0x3ccd4e6c15369fae], [0x3ff7f320a0f9f584, 0x3cc89c6dd9049b28],
    [0x3ff7fde80870c29c, 0x3ccff7fb944f9b3b], [0x3ff807f2112987c4, 0x3cca2f1c8e9d918d],
    [0x3ff811518cde39a4, 0x3cc05447fa03eec9], [0x3ff81a16e43f1908, 0x3cc4329f1998f8a6],
    [0x3ff82250768ac528, 0x3caf0c39b497d282], [0x3ff831516233f560, 0x3ca436c0009d0312],
    [0x3ff83ea8edb40f70, 0x3cc3574074adfb81], [0x3ff84a99fe251868, 0x3cca92990c33a178],
    [0x3ff8555a2787981c, 0x3cc89784728bb18a], [0x3ff85f14d43d81bc, 0x3cc037f0ee14ed60],
    [0x3ff867ed918ab138, 0x3c7ca07933f18e43], [0x3ff87001c35928d0, 0x3ccc968af3ea4b1b],
    [0x3ff87769eb8e9568, 0x3cc85bddfee6ebae], [0x3ff87e3aa32878ac, 0x3cb993c70f110e4c],
    [0x3ff884855a158b24, 0x3cb54d73b9f2246f], [0x3ff88a58ec949d14, 0x3c9b07443dd06ad8],
    [0x3ff88fc218ace9d8, 0x3ccbfc41f4fc3d28], [0x3ff894cbdb6bedf8, 0x3ccff00257350652],
    [0x3ff8997fbb8b19c0, 0x3c97652f3d7700a3], [0x3ff89de605acdbb0, 0x3cc43aa751e2a7f8],
    [0x3ff8a205fd55873c, 0x3ccd9fbae7ecadca], [0x3ff921fb54442d18, 0x3c91a62633145c07],
];

/// The cosine at each step of a sine
#[rustfmt::skip]
pub static COSINES: [[u64; 1]; 256] = [
    [0x3fefefbb9d85b0fd], [0x3fefef395a448f23], [0x3fefeeb513dad6c5], [0x3fefee2eca2f8598], [0x3fefeda67d29363e], [0x3fefed1c2cae202c], [0x3fefec8fd8a41794], [0x3fefec0180f08d4d],
    [0x3fefeb7125788eb6], [0x3fefeadec620c59f], [0x3fefea4a62cd782f], [0x3fefe9b3fb6288c8], [0x3fefe91b8fc375ed], [0x3fefe8811fd35a28], [0x3fefe7e4ab74ebec], [0x3fefe746328a7d7b],
    [0x3fefe6a5b4f5fcc9], [0x3fefe6033298f35f], [0x3fefe55eab54863e], [0x3fefe4b81f0975c2], [0x3fefe40f8d981d81], [0x3fefe364f6e07434], [0x3fefe2b85ac20b8e], [0x3fefe209b91c1028],
    [0x3fefe15911cd4957], [0x3fefe0a664b41914], [0x3fefdff1b1ae7bd8], [0x3fefdf3af89a087c], [0x3fefde823953f017], [0x3fefddc773b8fdde], [0x3fefdd0aa7a59702], [0x3fefdc4bd4f5ba8d],
    [0x3fefdb8afb85013f], [0x3fefdac81b2e9d6c], [0x3fefda0333cd5ad7], [0x3fefd93c453b9e8f], [0x3fefd8734f5366ca], [0x3fefd7a851ee4ac4], [0x3fefd6db4ce57a92], [0x3fefd60c4011bf04],
    [0x3fefd53b2b4b797b], [0x3fefd4680e6aa3c3], [0x3fefd392e946cfef], [0x3fefd2bbbbb7282d], [0x3fefd1e285926ea2], [0x3fefd10746aefd40], [0x3fefd029fee2c59f], [0x3fefcf4aae0350d3],
    [0x3fefce6953e5bf43], [0x3fefcd85f05ec87f], [0x3fefcca08342bb15], [0x3fefcbb90c657c69], [0x3fefcacf8b9a8886], [0x3fefc9e400b4f1f7], [0x3fefc8f66b876195], [0x3fefc806cbe41663],
    [0x3fefc715219ce558], [0x3fefc6216c833938], [0x3fefc52bac681266], [0x3fefc433e11c06b0], [0x3fefc33a0a6f4129], [0x3fefc23e283181f3], [0x3fefc1403a321e12], [0x3fefc040403fff3e],
    [0x3fefbebc72814922], [0x3fefbcb0348a8536], [0x3fefba9bc34003f7], [0x3fefb87f1d04d3a4], [0x3fefb65a40353637], [0x3fefb42d2b269ae4], [0x3fefb1f7dc279777], [0x3fefafba517fe194],
    [0x3fefad74897047dc], [0x3fefab268232aaf1], [0x3fefa8d039f9f658], [0x3fefa671aef21942], [0x3fefa40adf3fff2f], [0x3fefa19bc9018876], [0x3fef9f246a4d82ac], [0x3fef9ca4c133a0e7],
    [0x3fef9a1ccbbc73e4], [0x3fef978c87e9620c], [0x3fef94f3f3b49f56], [0x3fef92530d112508], [0x3fef8fa9d1eaa956], [0x3fef8cf8402596df], [0x3fef8a3e559f0408], [0x3fef877c102caa32],
    [0x3fef84b16d9cdcd0], [0x3fef81de6bb68056], [0x3fef7f0308390106], [0x3fef7c1f40dc4998], [0x3fef79331350b9c1], [0x3fef763e7d3f1c8c], [0x3fef73417c489e96], [0x3fef703c0e06c423],
    [0x3fef6d2e300b5f08], [0x3fef6a17dfe08474], [0x3fef66f91b08828f], [0x3fef63d1defdd5ef], [0x3fef60a229331eed], [0x3fef5d69f71316cc], [0x3fef5a29460084b3], [0x3fef56e01356328b],
    [0x3fef538e5c66e1a6], [0x3fef50341e7d3f42], [0x3fef4cd156dbd8e2], [0x3fef496602bd107b], [0x3fef45f21f531075], [0x3fef4275a9c7bf7c], [0x3fef3ef09f3cb431], [0x3fef3b62fccb289d],
    [0x3fef37ccbf83ed86], [0x3fef342de46f5d88], [0x3fef3086688d500e], [0x3fef2cd648d50c0c], [0x3fef291d82353a99], [0x3fef255c1193d949], [0x3fef2191f3ce2c66], [0x3fef1dbf25b8b0ea],
    [0x3fef19e3a41f0e4e], [0x3fef15ff6bc40824], [0x3fef121279616f80], [0x3fef0e1cc9a8142a], [0x3fef0a1e593fb59c], [0x3fef061724c6f3cd], [0x3fef020728d33fc2], [0x3feefdee61f0cbee],
    [0x3feef7b8b37939f8], [0x3feeef52390d1539], [0x3feee6c852e79225], [0x3feede1ae3a3af46], [0x3feed549cd40b9fc], [0x3feecc54f120186a], [0x3feec33c300303b3], [0x3feeb9ff6a08321f],
    [0x3feeb09e7ea970c1], [0x3feea7194cb92c17], [0x3fee9d6fb25fe740], [0x3fee93a18d19a137], [0x3fee89aeb9b3279f], [0x3fee7f9714475693], [0x3fee755a783c44e7], [0x3fee6af8c0405c60],
    [0x3fee6071c6475d29], [0x3fee55c563874c0b], [0x3fee4af370754aae], [0x3fee3ffbc4c25943], [0x3fee34de375800eb], [0x3fee299a9e54e61b], [0x3fee1e30cf09424b], [0x3fee12a09df34426],
    [0x3fee06e9debb556c], [0x3fedfb0c643045b7], [0x3fedef080043594b], [0x3fede2dc84043af9], [0x3fedd689bf9cd040], [0x3fedca0f824cee9f], [0x3fedbd6d9a65f123], [0x3fedb0a3d5462d1f],
    [0x3feda3b1ff5444f3], [0x3fed9697e3fa57ce], [0x3fed89554da10d2a], [0x3fed7bea05aa7acc], [0x3fed6e55d46ce40f], [0x3fed6098812d510a], [0x3fed52b1d219fc3e], [0x3fed44a18c449556],
    [0x3fed3667739c576f], [0x3fed28034ae7f155], [0x3fed1974d3bf3e18], [0x3fed0abbce84cc32], [0x3fecfbd7fa5f3181], [0x3fececc915322a24], [0x3fecdd8edb97805b], [0x3fecce2908d7bb4e],
    [0x3fecbe9756e2929a], [0x3fecaed97e47246c], [0x3fec9eef362bebd9], [0x3fec8ed8344674f1], [0x3fec7e942cd2cc10], [0x3fec6e22d28aa5b5], [0x3fec5d83d69c3c15], [0x3fec4cb6e8a0df7c],
    [0x3fec3bbbb693366c], [0x3fec2a91ecc52a36], [0x3fec193935d57cbd], [0x3fec07b13aa503ca], [0x3febf5f9a24b8648], [0x3febe412120c3773], [0x3febd1fa2d49cbf1], [0x3febbfb1957a2482],
    [0x3feba3e88e5c39ed], [0x3feb7e2e7c3ed68e], [0x3feb57aa912de205], [0x3feb3059735c5e90], [0x3feb0837a370523a], [0x3feadf417a62a16d], [0x3feab5732734fa47], [0x3fea8ac8ac79d249],
    [0x3fea5f3dddaa0225], [0x3fea32ce5c4305ef], [0x3fea057594a84fc8], [0x3fe9d72ebac16dd6], [0x3fe9a7f4c64dfe16], [0x3fe977c26ee7878a], [0x3fe9469227a84b4b], [0x3fe9145e1a6cf381],
    [0x3fe8e12022a5ab3a], [0x3fe8acd1c7a997f1], [0x3fe8776c367dda86], [0x3fe840e83aff1d1d], [0x3fe8093e385a3700], [0x3fe7d06620bd8524], [0x3fe796576c292765], [0x3fe75b090e40447a],
    [0x3fe71e716af8a794], [0x3fe6e0864a0050d6], [0x3fe6a13cc8a9b946], [0x3fe660894a2751cc], [0x3fe61e5f65d4d978], [0x3fe5dab1d341202a], [0x3fe59572539c229b], [0x3fe54e91981b7778],
    [0x3fe505ff24d0e46b], [0x3fe4bba92f53830a], [0x3fe46f7c7879a3bd], [0x3fe4216420369e50], [0x3fe3d14972795a11], [0x3fe37f13aba2fbb6], [0x3fe32aa7b2d3fd8f], [0x3fe2d3e7c7da540a],
    [0x3fe27ab321f3dcf1], [0x3fe21ee57bd01fd8], [0x3fe1c0568830ae9d], [0x3fe15ed9491d3888], [0x3fe0fa3b41afe8ad], [0x3fe0924377cc95c0], [0x3fe026b137474aca], [0x3fdf6e75051127be],
    [0x3fde87142982b1b1], [0x3fdd96799ba6f66d], [0x3fdc9bbc9bb903fa], [0x3fdb95c8d37c8daa], [0x3fda8351e7be222c], [0x3fd962c20e982feb], [0x3fd83220fb335650], [0x3fd6eeee8953be07],
    [0x3fd595e8ede2700d], [0x3fd422aeba618156], [0x3fd28f1c6c540fba], [0x3fd0d21c6aeb7150], [0x3fcdba59d10bfe08], [0x3fc92ca4f0107011], [0x3fc389d6226c1299], [0x3fb69af589b35963],
];

/// The arc sine at each step: its tail, itself
#[rustfmt::skip]
pub static SINES: [[u64; 2]; 288] = [
    [0x3ce4facce3dda158, 0x3fb022bc0ae53100], [0x3cc53bfc86f52717, 0x3fb062dd26afc300],
    [0x3ceefc676b1e2c99, 0x3fb0a2ff4a182100], [0x3ce1ee31546582c4, 0x3fb0e32279319d00],
    [0x3ce717fc8c7a10fa, 0x3fb12346b8101d00], [0x3cec61c29f168d56, 0x3fb1636c0ac82400],
    [0x3ce0b278d493a30d, 0x3fb1a392756ed200], [0x3ce019eb3576d563, 0x3fb1e3b9fc19e500],
    [0x3ce01a4e19fd9730, 0x3fb223e2a2dfbe00], [0x3cd8240822c1c109, 0x3fb2640c6dd76200],
    [0x3ce1c61651af678c, 0x3fb2a43761187c00], [0x3cdc1bbc8fbae9e8, 0x3fb2e46380bb6100],
    [0x3ce9a05f480b300d, 0x3fb32490d0d91000], [0x3cc80f3f201d555d, 0x3fb364bf558b3800],
    [0x3cd53fa3f37d7d7c, 0x3fb3a4ef12ec3500], [0x3ce1f2dc089b2b7e, 0x3fb3e5200d171800],
    [0x3ccbad42af3e3029, 0x3fb425524827a700], [0x3cb3264981c019ab, 0x3fb46585c83a5e00],
    [0x3ce8ca128eca213e, 0x3fb4a5ba916c7300], [0x3ccf717e6263c365, 0x3fb4e5f0a7dbdb00],
    [0x3cc280cadcaa9372, 0x3fb526280fa74600], [0x3cd2e1046e9af65a, 0x3fb56660ccee2700],
    [0x3cc0e26a3704d634, 0x3fb5a69ae3d0b500], [0x3cc35509ffb3692b, 0x3fb5e6d6586fec00],
    [0x3cd73b4b2eef9f46, 0x3fb627132eed9100], [0x3ce81489c5fc6859, 0x3fb667516b6c3400],
    [0x3ce7c2559e2b3bf6, 0x3fb6a791120f3300], [0x3ce5386d099cd0dc, 0x3fb6e7d226fabb00],
    [0x3cccf9ab98f38eeb, 0x3fb72814ae53cc00], [0x3c74df3dd959141a, 0x3fb76858ac403a00],
    [0x3ced6034406ee42c, 0x3fb7a89e24e6b000], [0x3ce705f1ef1cd1db, 0x3fb7e8e51c6eb600],
    [0x3cdfaedcf03994fe, 0x3fb8292d9700ad00], [0x3cc4bfbb9daa5c07, 0x3fb8697798c5d600],
    [0x3cef3d11e5e9a1e0, 0x3fb8a9c325e85200], [0x3ca5ff40d81f66fd, 0x3fb8ea1042932a00],
    [0x3ceabc77d9c9ad61, 0x3fb92a5ef2f24700], [0x3ce6f73c93286daf, 0x3fb96aaf3b328100],
    [0x3cde45a050f306a0, 0x3fb9ab011f819800], [0x3ceadca8832fd63c, 0x3fb9eb54a40e3a00],
    [0x3ca9a717be8f7446, 0x3fba2ba9cd080800], [0x3cd8507a6269824e, 0x3fba6c009e9f9200],
    [0x3ce658252020fcb0, 0x3fbaac591d066100], [0x3c9c7d5fbaec405d, 0x3fbaecb34c6ef600],
    [0x3cbc09479a9cbcfb, 0x3fbb2d0f310cca00], [0x3cef28a17fe9dc61, 0x3fbb6d6ccf145500],
    [0x3ce0913fed095469, 0x3fbbadcc2abb1100], [0x3cb6fad72acfe356, 0x3fbbee2d48377700],
    [0x3cb4465b588d16ad, 0x3fbc2e902bc10600], [0x3ce06e6b15208e58, 0x3fbc6ef4d9904500],
    [0x3ce52b8d28a954db, 0x3fbcaf5b55dec600], [0x3ce49c06d41b89d6, 0x3fbcefc3a4e72700],
    [0x3ca995b83421756a, 0x3fbd302dcae51600], [0x3ce1efa2f7a817d6, 0x3fbd7099cc155100],
    [0x3ce28abf86e5ba05, 0x3fbdb107acb5ae00], [0x3cebdc7b98b60287, 0x3fbdf17771051800],
    [0x3cc9f098e4a8575f, 0x3fbe31e91d439600], [0x3c01d3fac6029027, 0x3fbe725cb5b24900],
    [0x3c6304cc44aeedd1, 0x3fbeb2d23e937300], [0x3cedc1d2d6abe9c7, 0x3fbef349bc2a7700],
    [0x3cc424276e93a5b2, 0x3fbf33c332bbe000], [0x3cd937fc12a2a77a, 0x3fbf743ea68d5b00],
    [0x3cd7d469412d5605, 0x3fbfb4bc1be5c300], [0x3ce1625444b26007, 0x3fbff53b970d1e00],
    [0x3ce8892e889f1153, 0x3fc02aff52065400], [0x3cd399e6c452b129, 0x3fc06b84f8e03200],
    [0x3ce48bd9d825ac2c, 0x3fc0ac0ed1fe7200], [0x3cdd0a3f14435314, 0x3fc0ec9cee9e4800],
    [0x3cf6e566cc67785a, 0x3fc12d2f6006f000], [0x3cea23f388f8f708, 0x3fc16dc63789de00],
    [0x3cdf0dac810677c7, 0x3fc1ae618682e600], [0x3ce1fec043e0225f, 0x3fc1ef015e586c00],
    [0x3cf9a905409caf8e, 0x3fc22fa5d07b9000], [0x3cf55ef21838a824, 0x3fc2704eee685d00],
    [0x3cff8f2a58bc1c62, 0x3fc2b0fcc9a5f300], [0x3cbecf5f977d1ca9, 0x3fc2f1af73c6ba00],
    [0x3cf474ca7008baf7, 0x3fc33266fe688900], [0x3cee5601b524a2b7, 0x3fc373237b34de00],
    [0x3cd70a67f9c88f55, 0x3fc3b3e4fbe10500], [0x3ceab3b1771fb799, 0x3fc3f4ab922e4a00],
    [0x3ce8f60c5a19a049, 0x3fc435774fea2a00], [0x3cf590402efd87ed, 0x3fc4764846ee8000],
    [0x3ce7f386e5db094e, 0x3fc4b71e8921b800], [0x3cf3f6b5bf6a05e3, 0x3fc4f7fa2876fc00],
    [0x3ceb2216ee7a98af, 0x3fc538db36ee6900], [0x3cfabdbd213f8900, 0x3fc579c1c6953c00],
    [0x3cf0e31e6fe1ac47, 0x3fc5baade9860800], [0x3cf5f7c8466578c3, 0x3fc5fb9fb1e8e300],
    [0x3ce2da54fff947d4, 0x3fc63c9731f39d00], [0x3cf91980da09e656, 0x3fc67d947be9ee00],
    [0x3cc2ac8330e59aa5, 0x3fc6be97a21daf00], [0x3cff834061fdcad9, 0x3fc6ffa0b6ef0500],
    [0x3cc19692a5301ca6, 0x3fc740afcccca000], [0x3cfa1d31e70d14a1, 0x3fc781c4f633e200],
    [0x3ce2551a612ea884, 0x3fc7c2e045b12100], [0x3cd2f488a895499d, 0x3fc80401cddfd100],
    [0x3cd1e3b709c7d6f9, 0x3fc84529a16ac000], [0x3cfec1acb4fe144f, 0x3fc88657d30c4900],
    [0x3cf32965dd309857, 0x3fc8c78c758e8e00], [0x3cc8540ae794a2fe, 0x3fc908c79bcba900],
    [0x3cf8893fa4c1cfd5, 0x3fc94a0958ade600], [0x3cfc39374f500721, 0x3fc98b51bf2ffe00],
    [0x3cf9a458e91d3bf5, 0x3fc9cca0e25d4a00], [0x3cf2f1d43a653a56, 0x3fca0df6d551fe00],
    [0x3ccf60dca86d57ef, 0x3fca4f53ab3b6200], [0x3cf4a62717645434, 0x3fca90b777580a00],
    [0x3cfc0103de5980d0, 0x3fcad2224cf81400], [0x3cf253a9ddf4b964, 0x3fcb13943f7d5f00],
    [0x3cf478069d1854b7, 0x3fcb550d625bc600], [0x3cf781237ae75ca3, 0x3fcb968dc9195e00],
    [0x3ceabe97130ebc31, 0x3fcbd815874eb100], [0x3cfab817856177e3, 0x3fcc19a4b0a6f900],
    [0x3cfe394e1bf1eafd, 0x3fcc5b3b58e06100], [0x3ce35d275990bd9a, 0x3fcc9cd993cc4000],
    [0x3cea45ee1cc8ad1a, 0x3fccde7f754f5600], [0x3cf45880c3975321, 0x3fcd202d11620f00],
    [0x3cf6e107923ab243, 0x3fcd61e27c10c000], [0x3cfb24b0af3cae42, 0x3fcda39fc97be700],
    [0x3ce94755a9ea582b, 0x3fcde5650dd86d00], [0x3cd7078adb06553e, 0x3fce27325d6fe500],
    [0x3cead949008ea106, 0x3fce6907cca0d000], [0x3ce1d6b310d6fd47, 0x3fceaae56fdee000],
    [0x3cc16e99cedadb20, 0x3fceeccb5bb33900], [0x3cc75ee47c8b09e9, 0x3fcf2eb9a4bcb600],
    [0x3cd3ac6a1a6f3e83, 0x3fcf70b05fb02e00], [0x3cf7c199b3f05331, 0x3fcfb2afa158b800],
    [0x3cfc6cc3ea9e931c, 0x3fcff4b77e97f300], [0x3cf715dcb2782e6f, 0x3fd01b6406332500],
    [0x3d007bbd13f8869d, 0x3fd04cf8ad203400], [0x3d06c521567fcb11, 0x3fd08f23ce016200],
    [0x3d0967401a01f08d, 0x3fd0d1610f0c1e00], [0x3d097aa4020fe547, 0x3fd113b0c65d8800],
    [0x3d0d87369da09601, 0x3fd156134ada6f00], [0x3d0562b220f38e4a, 0x3fd19888f4342700],
    [0x3ce13ede7490b52f, 0x3fd1db121aed7700], [0x3cf8d7d6cc60eb61, 0x3fd21daf185fa300],
    [0x3d0765ae09dd611f, 0x3fd2606046bf9500], [0x3d09661619fa2f12, 0x3fd2a32601231e00],
    [0x3cf834546d533595, 0x3fd2e600a3865700], [0x3cb9efaf1d7ab552, 0x3fd328f08ad12000],
    [0x3cf35976b217dee2, 0x3fd36bf614dcc000], [0x3d0b2eeb0e59e070, 0x3fd3af11a079a600],
    [0x3cf0819827b33885, 0x3fd3f2438d754b00], [0x3d0c7b3c9413fc6a, 0x3fd4358c3ca03200],
    [0x3d0964bdc3d70397, 0x3fd478ec0fd41900], [0x3d0cdb89176122e8, 0x3fd4bc6369fa4000],
    [0x3d0839f45b8f25a7, 0x3fd4fff2af11e200], [0x3cc38d46d310526b, 0x3fd5439a4436d000],
    [0x3cec5facdc0a9fc5, 0x3fd5875a8fa83500], [0x3d082a056b89a1c8, 0x3fd5cb33f8cf8a00],
    [0x3ce62869782b2a8d, 0x3fd60f26e847b100], [0x3d04796c0a72c7ca, 0x3fd65333c7e43a00],
    [0x3cfd6a870a03117a, 0x3fd6975b02b8e300], [0x3ce3d9e5812799b1, 0x3fd6db9d05213b00],
    [0x3d08c6939f846807, 0x3fd71ffa3cc87f00], [0x3ce39c133af39b89, 0x3fd7647318b1ad00],
    [0x3d0db033ec17a30e, 0x3fd7a908093fc100], [0x3ce442bb6d219c7b, 0x3fd7edb9803e3c00],
    [0x3d003298182a0b9a, 0x3fd83287f0e9cf00], [0x3d0f476f79cd4d63, 0x3fd87773cff95600],
    [0x3cf5248bb71e4b38, 0x3fd8bc7d93a70400], [0x3cf4ffa86c03e743, 0x3fd901a5b3b9cf00],
    [0x3cdba4032d968ff1, 0x3fd946eca98f2700], [0x3cbe7be1ab8c95c9, 0x3fd98c52f024e800],
    [0x3cfdcb4229a88adc, 0x3fd9d1d904239800], [0x3cd818c3c1ebfac7, 0x3fda177f63e8ef00],
    [0x3cf7d17efea8203f, 0x3fda5d468f92a500], [0x3d0ee2b526a79dbc, 0x3fdaa32f09099800],
    [0x3cc545c014943439, 0x3fdae939540d3f00], [0x3cfd298f0bcb2a39, 0x3fdb2f65f63f6c00],
    [0x3d0f46219c3642fd, 0x3fdb75b577307500], [0x3d0b9096eb994d88, 0x3fdbbc28606bab00],
    [0x3ce912ecb3ffdc91, 0x3fdc02bf3d843400], [0x3d03c102038b704b, 0x3fdc497a9c224700],
    [0x3ce23577547dbe24, 0x3fdc905b0c10d400], [0x3cbf6217ae80aadf, 0x3fdcd7611f4b8a00],
    [0x3d08b9370246611b, 0x3fdd1e8d6a0d5600], [0x3cfe799a1caf5494, 0x3fdd65e082df5200],
    [0x3ce065d0ec2d5d4d, 0x3fddad5b02a82400], [0x3cf9f7adea9ee333, 0x3fddf4fd84bbe100],
    [0x3d0de46f5a51f49c, 0x3fde3cc8a6ec6e00], [0x3cdc78f6490a2d31, 0x3fde84bd099a6600],
    [0x3d0ba75db6ad4905, 0x3fdeccdb4fc68500], [0x3d0e881e78dacbed, 0x3fdf15241f23b300],
    [0x3d06d8897a7f6e8b, 0x3fdf5d9820299400], [0x3cf8c568e69982a7, 0x3fdfa637fe27bf00],
    [0x3d010f1ac0685d79, 0x3fdfef0467599500], [0x3cf20e63d153de0b, 0x3fe01bff067d6200],
    [0x3d01abda24b59907, 0x3fe04092d1ae3b00], [0x3d1b2991b98e444f, 0x3fe0653df0fd9f00],
    [0x3cfb5c445db0513a, 0x3fe08a00c1cae300], [0x3ced5941cd486e46, 0x3fe0aedba3221c00],
    [0x3d19b6701042299b, 0x3fe0e651e8522900], [0x3cf1f1be7bb3f0ec, 0x3fe1309cbf4cdb00],
    [0x3ce81dd055b792f1, 0x3fe17b4ee1641300], [0x3d0b31d463d6bbb9, 0x3fe1c66b9ffd6600],
    [0x3d14290186b44f69, 0x3fe211f66db3a500], [0x3d0052f0c90a1e8d, 0x3fe25df2e05b6c00],
    [0x3d10699cc524cc1e, 0x3fe2aa64b32f7700], [0x3d1b8343b81df8be, 0x3fe2f74fc9289a00],
    [0x3d1bdde431bc8275, 0x3fe344b82f859a00], [0x3d1d2619ba201205, 0x3fe392a22087b700],
    [0x3cf15d0b3143fe69, 0x3fe3e11206694500], [0x3cf1d367143da658, 0x3fe4300c7e945000],
    [0x3d0de5f1e93b0759, 0x3fe47f965d201d00], [0x3cfefd6da9a38a1e, 0x3fe4cfb4b09d1a00],
    [0x3ce2798b38e54193, 0x3fe5206cc637e000], [0x3d1cebe5ce361653, 0x3fe571c42e3d0b00],
    [0x3d06db04d58c602b, 0x3fe5c3c0c108f900], [0x3d10352125d3c782, 0x3fe61668a46ffa00],
    [0x3d1ce7c4b779da7f, 0x3fe669c251ad6900], [0x3d19c6b29937c576, 0x3fe6bdd49bea0500],
    [0x3d123bb8de524464, 0x3fe712a6b76c6e00], [0x3d14ed23742a1962, 0x3fe7684041897800],
    [0x3d04ded0bb1b85f5, 0x3fe7bea9496d5a00], [0x3d1440eb506ff105, 0x3fe815ea59dab000],
    [0x3d0903bfcfb17fe2, 0x3fe86e0c84010700], [0x3d1bb33f98d0cd75, 0x3fe8c7196b922500],
    [0x3d105e272d4d455a, 0x3fe9211b54441000], [0x3d1a3d6ecac25a3a, 0x3fe97c1d30f5b700],
    [0x3d1fa7fcde4fd007, 0x3fe9d82ab4b5fd00], [0x3d147bd207497d6d, 0x3fea355065f87f00],
    [0x3d140f495a7dfa2b, 0x3fea939bb451e200], [0x3cf73b63186f5ef5, 0x3feaf31b11270200],
    [0x3cf1e1722fb4750a, 0x3feb53de0bcffc00], [0x3d0c31ddd0ca6985, 0x3febb5f571cb0500],
    [0x3d1e11d7b6ab862f, 0x3fec197373bc7b00], [0x3d0d7f17f5265656, 0x3fec7e6bd023da00],
    [0x3cfd1a09a008995b, 0x3fece4f404e29b00], [0x3cd5a7fb0d1d4276, 0x3fed4d2388f63600],
    [0x3cdbda21f01193f2, 0x3fedb714101e0a00], [0x3ce7231177f85f71, 0x3fee22e1da97bb00],
    [0x3cf9e452a299b1d2, 0x3fee90ac13b18200], [0x3d1e431faf3d196b, 0x3fef009542b71200],
    [0x3cf4ca9c5fe08810, 0x3fef72c3d2c57500], [0x3d1aa68f14d779f2, 0x3fefe762b7774400],
    [0x3ced6e11782c28fc, 0x3ff02f511b223c00], [0x3d2971fc71c1ffc0, 0x3ff06c5c6f8ce900],
    [0x3d2654e5a5fb29de, 0x3ff0aaf261370000], [0x3cf8054c158610de, 0x3ff0eb367c3fd600],
    [0x0, 0x0], [0x0, 0x0],
    [0x0, 0x0], [0x0, 0x0],
    [0x0, 0x0], [0x0, 0x0],
    [0x0, 0x0], [0x0, 0x0],
    [0x0, 0x0], [0x0, 0x0],
    [0x0, 0x0], [0x0, 0x0],
    [0x0, 0x0], [0x0, 0x0],
    [0x0, 0x0], [0x0, 0x0],
    [0x0, 0x0], [0x0, 0x0],
    [0x0, 0x0], [0x0, 0x0],
    [0x0, 0x0], [0x0, 0x0],
    [0x0, 0x0], [0x0, 0x0],
    [0x0, 0x0], [0x0, 0x0],
    [0x0, 0x0], [0x0, 0x0],
    [0x0, 0x0], [0x0, 0x0],
    [0x0, 0x0], [0x0, 0x0],
    [0x0, 0x0], [0x0, 0x0],
    [0x0, 0x0], [0x0, 0x0],
    [0x0, 0x0], [0x0, 0x0],
    [0x0, 0x0], [0x0, 0x0],
    [0x0, 0x0], [0x0, 0x0],
    [0x0, 0x0], [0x0, 0x0],
    [0x0, 0x0], [0x0, 0x0],
    [0x0, 0x0], [0x0, 0x0],
];

/// RCPSS of an AMD Zen 3 for 1 + m / 4096: how far it lies, in 1/8192, from 1 / (1 + (m + 0.5) / 4096) rounded to 1/8192
/// ('a' one less, 'b' the same, 'c' one more)
pub static RECIPROCAL: &[u8; 4096] = b"\
    aabbbbbbbbccccccaabbbbbbbbccccccaabbbbbbbbccccccaabbbbbbaabbbbbbbbccccccbbccccccbbccccbbbbccccccbabbbbbbbbccbbbbbbcc\
    cbbbbbccccbbbbccccbbbbccccbbbbcccbbbbbccbbbbbbcbbbbbbbbbbbbbbbccccbbbbccbbbbcccccccbbbcccbbbcccccccbbbccbbbbcbccccbb\
    bbcbbbbbbbccbbbbbabbbaaaabaabbabbbbbbcbbabbabbbbbbcbbccbabbabbabbbbbbcbbbcbbccbccbccccccabbbbbbcbbcbbcbbbcbbcbbccbcc\
    bccbbccbccbccbccbccbbccbccbccbccbccbbcbbcbbcbbcbbcbbbbbbbbbbbbbbbbbabcbbcbbcbbcbbbbbbccbccbcbbcbbcbbbccbccbcbbcbbcbb\
    bccbcbbcbbbbbbbabcbbcbbbbabbabaacccbccbcbbcbbbbaababbbbbcbcbcbccababbbcbcbcbccccababbbcbcbcbcbccababbbbbbbcbcbcbbbbb\
    cbcbccccccccababbbbbbbbbcbcbbbbbcbcbcbcbcbcbbbbbcbcbcbcbcbcbbbbbcbcbcbcbcbcbbbbbcbcbbbbbbbbbbcbccccccccccbcbbbbbcbcb\
    cbbbbbbbbcbccbcbcbcbcbcbbcbccccccbcbcbcbccbccccccbcbcbcbbcbccccbcbcbcbbbabbabbbbcbbcbccbbbcbbcbccbccccccabbabbbbbbbc\
    bbcbbbbbbcbbcbbcbccbbbcbbcbbcbccbccbbbcbbcbbcbbcbccbbbbbbbbbcbbcbbcbabbabbbbbbbbbbbbbbcbbcbbcbbcbbcbbbbbbbbbbbbbbbbb\
    bbbbbbbbbbbbbbbbbbcbbcbbcbbcbbbbbbcbbcbbcbbcbbbbbbcbbcbbbbbbbbbbbbbbbbbbbabbabbabccbccbccbbcbbbbaabbbabbbbbbbcbbabbb\
    cbbbcbbbccbbbbbccbbccbbcccbcbbbccbbccbbcccbcbbbccbbccbbcccbcbbbccbbccbbbccbbbbbbcbbbbbbbbcbbbccccbcccbccccbcbbbccbbb\
    cbbbbcbbbbcccbcccbbcccbbbbbbbbbbbabbbbabbbbbcbbbbbbbbbabbbbbcbbbbbbbbbabbbbbcbbbbabbbbabbbbbbbbbbaabbbaabccccbbccbbb\
    bcbbbbbbbbbbbbccbbbbcccbbbbcccccbcccbbbabbbbbbbcbbbbbbcbbbbbbcccbbbbbccbbbbbccccbbbbcccbbbbbccccbbbbcccbbbbbbcccbbbb\
    bccbbbbbbbccbbbbbbbbbbbbbbbbabbbcccbbbbcccccbbbbbccbbbbbbbbbbbbbcccbbbbbccccbbbbbbbabbbbbbbbaaaacccbbbbbbbbbaabbcccb\
    bbbbbbbbabbbcccbbbbbbbbbabbbbbbbbbbbbbbbbbbcbbbbbbbbbbbbbbbbbbbcccccccccccccbbbbbbbbbbbbccccbbbbbbbbbbbbbbbbbbbbbbbb\
    bbbbbbbcccccccccccccccccbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\
    bbbbcccccccccccccccccccbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbcbbbbbbbbbbbbbbbccccccccccbaaaaabbbbbbbbbbbbbbbbbbbbbbbbbb\
    bbbbbbcccbbbbbbbbbbbbbccccbbbbbbbbbbbbccccbbbbbbbbbbbbcccbbbbbbbbbbbbbbbbbbbbbbbbbbaaabbbbbbbbbbbbbbbbccccccbbbbbbbb\
    bbcbbbbbbbbbccbbbbcccccccbbbbbbbbbcbbbbbbbbbcbbbbbccccbbbbbbbbbbaabbbbbbbaaabbbcccbbbbcccccbbbbccccbbbccccccaaabbbbb\
    aabbbbbbaaabbbbbaabbbbbbbbbccccbbbcccccbbbbcccbbbbccccbbbbbccbbbbbccbbbbbbbbbbbbbbbbbbbbcbbcccccbbccccbbbbbccbbbbbcb\
    bbbbbbabbbbbaabbbbaabbbccbbbbbcbbbbbcbbccccbbbcccbbbbbbbbbbbbabbbbbabbbcbbbbbbbbbbbbbbbcccbbbbcbbbbbbabbbbabbbbbbbbb\
    babbbbabbbbbbbbbbabbbbabbbbbbbbbbabbbbabbbbabbbbbbcccbbcccbbcccbbbccbbbccbbbccbbbbcbbbbcbbbbcbbbbabbbbabbbbabbbbbbcc\
    bbbccbbbccbbbbbbbbbbbbbabbbbbbcccbbccbbbcbbbbbbbbbabbbbabbbabbccbbbcbbbbbbbbcbcccbbccbbbccbbbbbbbbabbbaabbaabbcbbbbb\
    bbbabbbabbbbbbcbbbcbbbcbbbbbbbccbbccbbccbbbcbbccbbccbbcbbbbbbbcbbbcbbbcbbbbbbbcbbbcbbbcbbbabbbbbbbbbbbbbbbabbabbbabb\
    babbcbbcbbccbbccbbccbbbbbbcbbbcbbbbbbbabbbbbbabbbabbbbbcbbccbbcbbbcbbbabbbbbbabbbabbbbbcbbcbbbcbbbbbbbabbabbbabbaabb\
    bbbbbbcbbbbbbabbcbbcbbccbbcbbbbbbbbbbbbbbbbcbbcbbbbbbcbbcbbcbbccbbcbbcbbcbbccbccbbcbbcbbccbccbccbbcbbcbbccbccbccbbcb\
    bcbbccbccbccbbcbbcbbcbbccbccbbcbbcbbcbbcbbcbbbbbbbbbbbbcbbcbbbbbbbbbbbbbbbbbbabbabbabbabbabbbbcbbcbbcbbcbbcbbbbbbbbb\
    bbbbbbbbcbccbccbccbccbccbbcbbbbbbbbbbbbbbabbabbabbabbabbabaababbabbabbbbbbbbbbcbbbbbbbcbbcbbcbccbcbbcbccabbabbbbabba\
    bbbbbbbbbbbbbbbbbbcbbbbbbbcbbcbbbbcbbcbbcbcbbcbbcbccbcbbcbccbccbcbccabbababbabbababbabbababbabbabbbbabbababbabbababb\
    abbababbabbababbbccbcbccbcbbcbccbcbbcbcbbcbbcbcbbcbbbbcbbcbbbbcbbbbbbbbbbbbbbbbbbbbabbbbabbbbabbbccbcbccbcbccbcbbcbb\
    bbcbbbbcbbbbbbbabbbbabbbbabbbcbbcbcbbcbcbbcbbbbbbbbbbbbbbabbbcbbcbcbbcbcbbcbbbbbbbbbabbbbabbbcbbcbcbbbbcbbbbbbbababb\
    ababbababcbbbbbbbbbbbabbbcbbcbcbbbbcbbbbcccbcbccbcbcbbcbbbbabbbbababbababcbbbbbbbbbbbabbbcbbbbcbbbbbbbbbabababbbbaba\
    bbbbababbbbbbabbbbbbababbbbbbabbbbbbababbbbbbabbbbbbababbbbbbababbbbabababbbbabababbbcbcbcbccbcbcbcbbcbcbcbcbbcbcbcb\
    bbbbbcbcbbbbbbcbbbbbbbbbbbbbbbbbababbbbbbabababbbcbcbcbcbbcbcbcbbbbbbbbcbbbbbbbbababbbbbbababababcbcbcbcbbbbbbcbbbbb\
    bbbbbababbbbbcbcbcbbbbbbcbcbbbbbbbbabababbbbbcbcbcbbbbbbbbcbbbbbbbbabababababbbcbcbbbbbbbbbbbcbcbcbbcbcbcbcbbbbbbbba\
    bababababbbcbcbbbbbbbbbbbcbcbcbbbbbbbbbbbccccccbcbcbcbcbbbbbbbbabababababbbbbbbabababababcbcbcbbbbbbbbbbbcbcbcbbbbbb\
    bbbbbcbcbcbbbbbbbbbbbcbcbcbbbbbbbbbb";
